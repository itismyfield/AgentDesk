# Native settlement: historical counterexamples and the channel owner
<!-- doc-path-refs: removed src/services/discord/inflight/removal/custody_notice/input_evidence.rs -->

Original code SHA: Before `4c3b982d0c52e4b3f5da41d3cf768b27ceb566ff`, After `6ffc8d40b392a6d5357ee5b7c3c6d103d5228818`.

`ChannelSettlement.tla` is the central model of the native settlement redesign
(`design-native-redesign` §2.7). The constant `After` picks the structure. `After = FALSE`
is a counterexample generator, not a selectable backend. `After = TRUE` models the active design: each channel's `ChannelSettlement` owns
its commit and its effect work, keeps one uncommitted candidate per channel, and leaves
NotSent and Abandoned siblings out of the receipt rival set.

The existing native control model leaves out the mutex and the flock
(`native-attribution-control.report.md`), so its GREEN result cannot show anything about
contention between channels. Only the Before cases share these two resources:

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
The model stores the kind, execution and two ends in the barrier. A native closer must
match execution 1. A missing end prevents barrier capture. The model tries an absent
range, the incorrect span `<<0, 3>>` and the exact span `<<1, 3>>` at commit.

`TypeOK` checks `EvidencePreserved` in the existing configurations. Both terminal states
must retain the captured barrier, the original cancellation range and the same owners.
The Rust regression `legacy_interrupt_supersession_preserves_barrier_and_cancelled_range`
checks the full witness, stored source identity, missing transcript, forged proofs and
snapshot round trips. `owned_closer_requires_native_receipt_and_preserves_its_cancelled_range`
checks the opposite ownership case. Explicit retirement is outside this boundary.

Paths in this table start at `src/services/`. The phase file is
`turn_orchestrator/native_settlement/state.rs` and the legacy validator is
`tui_input/human_frame/history/v2/native_barrier.rs`.

| Transition | Rust implementation |
|---|---|
| `Receipt` → `Receipted` | `turn_orchestrator/native_settlement.rs:345–388,424–430` checks and records the row owner. `native_settlement/state.rs` retains the membership receipt. |
| `RecordBarrier` → `Barriered` | `native_barrier.rs` selects live or stored source validation and verifies the interrupt claim. `native_settlement/state.rs` constructs the witness and checks ownership at `turn_orchestrator/native_settlement.rs:389–398`. `native_settlement/state.rs` captures the barrier. |
| `CommitSuperseded` → `OutcomeCommitted` | `native_settlement/state.rs` requires the captured proof, checks the foreign span and records the supplied range and barrier. |
| `AckCleanup` → `CleanupDone` | `native_settlement/state.rs` carries the receipts, barrier and outcome into the cleaned snapshot. |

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

The initial model covered `src/services/turn_orchestrator/native_settlement.rs` in isolation.
The Bundle B table below maps the activated paths and supersedes historical line numbers.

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
| `Finish` | `native_settlement/state.rs` calculates remaining completion space and checks the normal budget. `store.rs:275–296` includes or removes the frozen metadata in that same candidate. |
| `DrainPublish` | `store.rs:118–141,166–183` publishes and confirms the write. `native_settlement.rs:225–235` commits the matching revision. |
| `DrainRestart` | `store.rs:100–102,307–340` reloads the durable state without a pending candidate. `store.rs:249–254` enforces the stored quota on reopen. |

| Model (Before) | Code (at the Before SHA) |
|---|---|
| `Lock` / `Publish` | `Registry::locked` (`history/v2.rs`): cache Mutex, flock, pending, `refresh`, apply, `prune_due`, `publish` |
| `StallIo` | the publication's parent-directory fsync (`durable_publish::flush_dir`); harness latch `flush_probe::Plan::block` |
| `ClearBusy` | `/clear` native custody admission refused as `native control cache busy` for its retry window (`queue_io.rs` `count_unknown`) |
| `Take` / `DbDone` | `handle_native` awaits `NativeCleanup::drive` (historical `handle_native`) |
| `StallDb` | `record_native_terminal` → `receipt_settle::settle_terminal` (historical `record_native_terminal`); harness latch: an open transaction holding the `turns` row |
| `Receipt` | `try_scoped_native_receipt` → `collision::contested` (historical `try_scoped_native_receipt` and `contested`) |
| `Notice` | boot custody InputNotSent notice withdrawn only by `Delivered` (`custody_notice/input_evidence.rs`) |

## Code RED harness

The original `native_redesign_red` module in `src/services/discord/turn_finalizer/native_input_tests.rs`
kept the following cases ignored at P2. Test names below identify the traces,
not evidence of a Rust run at the cutover.

| Trace | Test |
|---|---|
| R1 + `/clear` | `r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel` |
| R2 | `r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg` |
| R3 | `r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg` |
| cost | 공용 기록과 그 잠금을 #9054에서 지워 채널끼리 나눠 쓰는 비용이 없다. |

## P4 S2–S4 input ownership and history replay

On 2026-12-13 the lane compared model blobs `f02f8fd2d83bb034ba548a823d059c2c75503fa4`
and `d6140db5b2edc4ad6aea65ae565baed2bf4365ec` with the same six cfg files.
The source baseline was `d1318068bd`. Main through `0bc93c8d44` already includes
S1, its Unix evidence tests and P3b1 drain admission. Stored identity validation
was still private to the runtime crate. S2–S4 share that validator across crates.

| Configuration | Violations before this edit | Violations after this edit |
|---|---|---|
| ChannelSettlementBefore | NoCrossChannelIoWait, NoCrossChannelDbWait, ClearCountKnown, NoNotSentRival, NoFalseInputNotSent, IndependentChannelEventuallySettles | Same six |
| ChannelSettlementAfter | None | None |
| ChannelSettlementStoreBefore | DurableRevisionNeverRegresses, NoOldEpochMutation, NoSuccessorOpenBeforePriorWorkerJoined, NoEpochReuse, CommittedIsDurable | Same five |
| ChannelSettlementStoreAfter | None | None |
| ChannelSettlementDrainBefore | NoNewDrainSource, NoHeldCompletion, FrozenAcrossRestart, DrainReachesNormal | Same four |
| ChannelSettlementDrainAfter | None | None |

`scripts/ci/statecharts_tlc.py::check_cfg` found all five StoreBefore violations on
each revision, then reached the local time limit during its final search. TLC ran
the remaining `TypeOK` check separately with three workers on each revision.
Both searches exhausted 9,398,148 generated and 1,451,540 distinct states.
The other five configurations completed directly.

`Plan` selects the ordered unit ⟨1,2⟩. A new nonce can take the split unit ⟨2⟩
or the merged unit ⟨3,2⟩ after a key or receipt. `FirstKeyForPlan` checks every
input against earlier keys. `Receipt` also considers a competing historical writer
and checks every input against delivery owners. `TypeOK` checks `SingleOwner` for
both sets. The six cfg files exercise Spec, StoreSpec and DrainSpec. They do
not execute PermitSpec or model the Rust batch permutations, UUID mapping,
transaction failures within normalization, compaction of input records or the callback count.

### Transition and entry point inventory

Paths are relative to `src/services/`. The settlement module is
`turn_orchestrator/native_settlement.rs`. Bare child filenames refer to
`turn_orchestrator/native_settlement/`.

| Model action or entry point | Code and observable contract |
|---|---|
| Init, Arrive, FollowArrive | native_settlement.rs:164–185,187–203 and store.rs:68–119 open one channel, read the epoch and accept an event. |
| Lock, FollowLock, StallIo, Publish, FollowPublish | tui_input/human_frame/history/v2.rs holds the legacy lock. native_settlement.rs:187–250 and store.rs:118–183,194–221 admit one pending candidate per channel and wait for its own worker. |
| ClearTry, ClearAdmit, ClearBusy | discord/queue_io.rs:149–276 handles the existing clear result. P6 owns live cutover. |
| Submit, Take, StallDb, DbDone | The historical actor awaited `handle_native` and `record_native_terminal` in sequence. The channel driver below replaces this ordering. |
| Plan, FirstKeyForPlan, FirstKey, ReplaceReservation | native_settlement/state.rs, native_settlement.rs:297–325,454–488, turn_orchestrator/queued_head/v2.rs:332–374,471–498,839–845, turn_orchestrator/queued_head/v2/actor.rs:100–112, turn_orchestrator/queued_head/v2/attempt.rs:83–116 and turn_orchestrator/queued_head/v2/readiness_hold.rs:508–530 check the head and ordered followers, every source ID, input fence, prior send, reservation stamp and durable intent before the callback. |
| Notice, input_not_sent | native_settlement.rs:276–284,319–324,424–444 updates and queries one durable record per original. native_settlement/state.rs keeps all live and unsent members. When the last attempt of a sent member leaves, a Discord ID advances the input fence and an automatic ID joins the exact refusal set. discord/inflight/removal/custody_notice/input_evidence.rs:33–59 is the legacy consumer. |
| Legacy evidence inventory | `turn_finalizer/native_prepare.rs` checks history, custody and V2 once at activation. It transfers the exact live primary or retires the unmatched record without replay. An activated channel recovers its existing v4 snapshot and ordered members. |
| Plan → Planned, BindSource → Bound or late Keyed binding | native_settlement/state.rs, tui_input/human_frame/history/v2/native_validation.rs:13–48, native_settlement.rs and AttemptPhase::apply compare source expectations and frame. New reservations and recovered registrations use the exact SHA-256 digest. The numeric v4 hash has its own variant in FrameHash. |
| Planned/Bound → NotSent, Abandoned, Keyed | AttemptPhase::apply in native_settlement/state.rs. Exact no-key or matching pre-key discard permits the corresponding no-key state. Unknown, MayHaveSent and unresolved Reserved become Keyed even without any_key. Missing key history cannot authorize a receipt or terminal. |
| Receipt → Receipted, provenance | native_settlement/state.rs, native_settlement.rs and ChannelStore::record_exact_receipt. Incomparable hashes retain eligible live rivals. A live receipt retains its exact source, identity, and end. It preserves the delivery owner and input counts. |
| RecordBarrier → Barriered | native_settlement/state.rs, tui_input/human_frame/history/v2/native_barrier.rs and Barrier::validate check stored witnesses and owners after all memberships. An unconfirmed foreign prompt stays Barriered. |
| CommitSuperseded, CommitOutcome, CommitControl → OutcomeCommitted | native_settlement/state.rs, tui_input/human_frame/history/v2/native_proof.rs:10–65 and AttemptPhase::apply dispatch by proof. Both supersession kinds require a range from membership end to closer end. native_settlement.rs invokes Barrier::validate at capture and commit to check provider, full target including execution nonce, row owners, source and generation. Control retains the verified row and notice UUID through cleanup. A normal cancellation may also carry a range. |
| AckWithdrawalNotice, AckCleanup → CleanupDone | AttemptPhase::apply in native_settlement/state.rs replays saved acknowledgements only. The current effect owner retires only after receipt, projection, lease and V2 acknowledgement. |
| Issue, Rename, FailRename, SyncFail | native_settlement.rs:232–274 and store.rs:118–183,194–221,263–305 stage once, publish once, commit on matching acknowledgement, discard on confirmed failure and hold an uncertain write. |
| Close, Crash, Reopen | store.rs:45–49,68–113,187–192,240–261,307–340 join the worker and reconstruct the next epoch from the confirmed file. |
| DrainInit, DrainSettle, DrainBind | native_settlement.rs:103–150,327–445, store.rs:240–261, native_settlement/state.rs freeze and enforce existing drain rights. A history batch cannot bypass a frozen drain. |
| Stage, Finish, DrainPublish, DrainRestart | native_settlement.rs:187–274, store.rs:118–183,240–340 stage and publish quota changes in the same revision and reload them on reopen. |

### Behavioral evidence

RED commit `bacec6aece036a5d06e4ce63c7c9e7b5dbc47a72` passed workspace check.
Three selected tests failed their behavior assertions, exit 101. The partial
publication baseline used successive durable events because S1 had no batch API.

| New test in native_settlement/tests/evidence_contract.rs | Test policy | RED observation and acceptance assertion |
|---|---|---|
| p4_originals_share_first_key_and_delivery_ownership | ② | Two callbacks instead of zero. Check the split and merged reservations, generation 5, episode 91 and extra fields, secondary floor, rejected ownership transfer, independent followers and compaction before and after source closure. |
| p4_uncertain_reservation_cannot_be_reissued_without_key_history | ② | One callback instead of zero after queue adoption. Check send classifications and reject mismatched nonce, identity, discard, frame and no-key evidence. |
| p4_legacy_interrupt_supersession_preserves_barrier_and_cancelled_range | ② | Conflict left attempts, inputs, rows and revision at (1,1,1,5) instead of (0,0,0,0). Compare permutations, repeated input, missing transcript, stored witness, exact closer range, pending operator release, cleanup, ownership and callback count after reopen. |

GREEN commit `541a8c7ef970277a37272e8fabd0f92844696aa4` passed the workspace
library and test check on Linux. The GCP job `i9054-p4-input-attribution-rv1-rg`
ran each suite with one test thread.

| Suite | Selected | Passed | Failed | Ignored | Exit |
|---|---:|---:|---:|---:|---:|
| adk-engine settlement, including the three extended regressions above | 33 | 33 | 0 | 0 | 0 |
| adk-runtime writer terminal evidence | 2 | 2 | 0 | 0 | 0 |
| agentdesk PostgreSQL recovery | 2 | 2 | 0 | 0 | 0 |

The PostgreSQL tests exercised the legacy recovery paths in
`native_8148_terminal_stored_interrupt_barrier_replays_live_and_after_boot_pg`
and `hold_bound_native_control_recovers_notice_after_release_commit_interruption_pg`.
The settlement tests exercised candidate restore, compaction and reopen.

The historical receipt UUID and its authenticated byte interval are inputs from
P3b2. This layer checks their consistency with the registration and proof.
The live PostgreSQL comparison is discord/turn_finalizer/native_terminal_tests.rs:20–94.
P3b2 still owns file ingestion and prefix authentication. P6 still owns host
integration and the other-channel cost acceptance test.

### P4 KEEP_CURRENT regressions

On GCP, `d856fd83e169bc09e914dc4acf8d01c363d26ad4` passed the workspace
library and test check. Job `i9054-p4-input-attribution-kc-red` selected four
existing tests and all four failed their assertions (exit 101).

Job `i9054-p4-input-attribution-kc-rg` verified the merged Rust and model sources
at `83024fe19d07333766930ee5e49cdeaaf2b73bce`. The workspace library and
test check passed. The single-threaded adk-engine runs passed 33/33 for
`native_settlement` and 56/56 for `queued_head`, with zero failures and zero
ignored tests. The four regressions below ran in the first suite.

| Regression (policy ①, ②) | RED observation | GREEN observation | Result |
|---|---|---|---|
| `not_sent_sibling_never_contests_the_absorbed_attempts_receipt` | B took revision 7. | B received `Contested("a")`. The reopened v4 state and revision stayed unchanged. | PASS |
| `p4_legacy_interrupt_supersession_preserves_barrier_and_cancelled_range` | v4 replay returned ImportBlocked. | A committed one cancellation over [30,40). Rows and input counts stayed unchanged. Replay after reopen made no change. | PASS |
| `owned_closer_requires_native_receipt_and_preserves_its_cancelled_range` | A accepted a barrier from a different execution. | A different execution or file left state unchanged. The same execution reached cleanup with the exact range. | PASS |
| `p4_uncertain_reservation_cannot_be_reissued_without_key_history` | A forged follower took revision 1 and B got KeyAlreadyIssued. | The batch was rejected. Independent B received one callback. A real follower received zero after splitting, merging and restarting. | PASS |

`ChannelSettlement.tla` lines 87–122 and 312–356 model the saved member order,
the three hash comparisons and the same execution and exact interval guards at
both proof boundaries. An unresolved incomparable competitor leaves the receipt
unchanged. All six cfg files retain their expectations. The Rust fixtures cover
v4 serialization, queue recovery, callback counts, record permutations and late
conflicts. TLC does not model those details.

The scoped TLC run passed 6/6 configurations in 23 runs with final `STEP_RC=0`.
Before reproduced the expected six channel, five store and four drain violations.
All three After configurations had zero violations. The Rust tests use temporary
stores and queue owners. Live Herdr, tmux and thread routing remain outside P4.

The repair estimate was +120 production lines (+94 to +147). The pipeline
`pr_cap_prod.py` measured +182 (+215/−33) from `9c2958ea15` to `97eb5f95bf`,
before the main merge. The complete P4 branch measured +815 (+970/−155) against
`8ca53a1aa2`, below the +5000 cap. The added checks retain exact membership,
owner and interval matching across restart and validate the execution again
at commit. All four changes use the existing candidate and publication path.

TEST_OVER_PROD: The four category ① regressions need a serialized v4 fixture, real queue transitions, negative evidence controls and callback counts across reopen. Consolidating shared fixtures also changed existing test lines. The repair added 556 test lines against 248 changed production lines. The full branch added 1131 against 1125. No test file or test case was added.

### P4 bundle A regression for stored ranges

At `aea283bd01301c255c8bb123d43d078b7571f7cc`, GCP job
`i9054-bundle-a-p4-red` passed the workspace check. The single regression
`p4_legacy_interrupt_supersession_preserves_barrier_and_cancelled_range`
failed at [evidence_contract (묶음 A 기록 L988)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/turn_orchestrator/native_settlement/tests/evidence_contract.rs#L988) with `ImportBlocked` instead of
revision 2 (exit 101). Both cases remove the v4 execution attribution.
The second retains the ends of the two receipts and the stored barrier.

`native_settlement/state.rs` checks for a missing identity independently of a missing
end on unresolved rows. The same batch must prove the registration and every
owned membership before the barrier and outcome can advance. The two cases
share the checks for an absent closer, a conflicting end, unchanged input and
row ownership, cancellation over [30,40) and idempotent replay after reopen.
The model's `Verified` predicate at capture and commit still requires the same
execution. The Rust fixture covers the two wire representations.

### Bundle A: inactive effects, controls, and boot

Bundle A prepared these ports without activating them. This is a historical
mapping. It is not a second backend for Bundle B.

| Model transition | Scoped code and entry |
|---|---|
| C/E: outcome, exact effect claim, acknowledgement | `turn_orchestrator/native_settlement/effects_and_delivery.rs`: `publish_effect`, `apply_effect`, `effect_claim`, `ack_effect`; `store.rs`: `wait_commit`. Only a promoted commit exposes a claim. The payload is discarded after the last durable obligation; its identity and logical wake remain. |
| Receipt, projection, lease, queue eligibility | `discord/turn_finalizer/native_effects.rs`: `dispatch`, `run`, `release`; `discord/receipt_settle.rs`: `commit_native_receipt`; [Bundle A's retired projection adapter](https://github.com/itismyfield/AgentDesk/blob/939bc981093633e419d63fdfe2977c7f9571b923/src/services/discord/inflight/clear_store/snapshot.rs#L72-L165). Only exact old row plus successful flush retires; a proven successor is kept. Absent rows and unproved leases hold. |
| T2, clear fence, removal, selector, host confirmation | `native_settlement/control.rs`: `apply_clear` and `commit_clear` gate independent acknowledgements. `src/db/dispatched_sessions/rotation_selector.rs`: `clear_selector_pg` resets the exact selector and updates the resume-fence token and channel clear boundary in one PG transaction. This slice does not wire the selector CAS into the live clear command. The count is unknown until the precise set is proved. |
| Classifier refusal | `discord/turn_finalizer/native_effects.rs`: `capture_classifier_result`, `classifier_refusal`, `close_refusal`. The durable member and exact refusal row must yield the canonical O classifier key. Generic cancellation cannot close this view; there is no new body POST. |
| D: queued reservation cancel, active intent, foreground claim, terminal result | `native_settlement/control.rs`: `cancel_queued_reservation`, `request_native_control`, `claim_native_control`, `NativeControlPermit::perform`, `apply_native_control`. The permit is live-only; the durable result is not a synthetic terminal outcome. |
| F: closed intake, stopped writer, existing durable-only recovery | `native_settlement/state.rs`: `inherit_keyed`; `store.rs`: `inspect_boot`, `load_existing`; `native_settlement/boot.rs`: `inspect_channel`; `discord/runtime_bootstrap/native_input.rs`: `settlement_boot::inspect`. These entry points do not start or recover a host. An unproved activation or descendant, missing debt, corrupt digest or mismatched selector scope holds that channel. |

The historical Bundle A model exercised these
cases as independent small scenarios; it does not represent full PG sessions or
Discord/host traffic. TLC 1.7.4 with the scoped repo runner matched all six
configurations (83.0s, exit 0). Channel Before: 14 safety counterexamples and
one liveness counterexample. StoreBefore: seven safety counterexamples.
DrainBefore: four unchanged. Channel After generated 367,464 states, 82,032
distinct. StoreAfter generated 111,760, 34,244 distinct. DrainAfter generated
158, 88 distinct. QueueEligible, verified termination and confirmed existing
boot are reachable. So are held unknown projection and held visible-only boot.

The Rust fixtures `native_effects_db_wait_and_late_ack_isolated_pg`,
`queued_t2_clear`, `classifier_refusal`,
`durable_native_controls_cannot_act_on_a_successor` and
`candidate_boot_keeps_custody_without_accepting_unconfirmed_activation` are
separate evidence for physical storage, ownership and typed call boundaries.
They were not executed for this revision. The bounded model does not prove
physical wake delivery or identify an effect whose external completion was
not acknowledged. P6d must consume committed queue eligibility when it connects
the existing wake path, retain unresolved debts, and wire only the single owner.

Same-turn-ID replacement of transcript body and events is outside Bundle A.
Its inactive terminal port called the pre-existing transcript writer. Bundle B
adds the conditional write below without relaxing projection, selector, lease,
queue or effect checks.

## Bundle B: one-way activation and handoff

The After configurations use a channel owner, not a choice between old and
new writers. The Before configurations still generate the historical failures.
The drain model checks existing snapshot quotas. The boot model distinguishes
verified pending input from an unmatched legacy record. There is no reverse-format reader in this contract.

Paths in the next table start at `src/services/`. The owner files are in
`turn_orchestrator/native_settlement/`. Discord paths start at `discord/`,
and database paths start at `src/db/`. The boot, effects, source, clear,
control and two-channel contention cases are separate finite scenarios.

| Transition and invariant | Entry and evidence |
|---|---|
| `BootJoin`, `InterpretExisting`, `FirstActivationOwnsPending` | `runtime_bootstrap/native_input.rs` checks closed intake and the singleton root. `turn_finalizer/native_prepare.rs` checks the writer, episode and transcript. `boot.rs` matches V2 originals. `native_settlement/state.rs` rebuilds a verified primary through Plan, BindExactSource and MarkKeyed. Unmatched records end with the previous owner. V2 retains uncertain sends without resubmission and keeps unsubmitted items queued. Unreadable storage, an active writer or orphan channel files prevent publication. |
| `ConfirmManifest`, `BootOnlyOpensDurableExisting`, `ForwardBootKeepsDebt`, `NoLegacyRestartDuringAdoption` | `boot.rs` publishes first snapshots, stamps and the manifest together. `store.rs` validates lineage, epoch, revision and digest. A valid restart loads its saved obligations without repeating the legacy scan. `runtime_bootstrap/queued_recovery.rs` includes previously activated channels. |
| `Arrive`, `Lock`, `Publish`, `FollowLock`, `NoOvertakeUncommitted`, `NoCrossChannelIoWait` | `router/message_handler/provider_dispatch/owner_input/native_input.rs:78–128,231–256` selects the exact owner; `store.rs:193–299` serializes a channel candidate and waits for its own worker. `runtime_bootstrap/o_writer_host.rs:275–296` supplies the channel evidence port. `turn_finalizer/active_supply.rs:68–169,198–302` checks the observed binding and the committed attempt before changing the owner. |
| `Submit`, `Take`, `DbDone`, `NoCrossChannelDbWait`, `EffectAck`, `NoOldAckChangesSuccessor` | `turn_finalizer/native_effects.rs` extracts the claim and drops the store lock for the operation. `native_settlement/effects_and_delivery.rs` verifies the exact claim. `turn_finalizer/native_completion.rs:316–408` uses `session_transcripts.rs:239–295,500–555` to guard body and events on a reused turn ID. The SQL comparison itself is not a TLC action. |
| `RetireProjection`, `ProjectionCrash`, `ProjectionProofThroughAck` | `turn_finalizer/native_effects.rs` (`run`, `stage_projection`, `discard_projection`). An executed primary registers its Discord reactions with the outcome, including when it has an inherited inflight row. The terminal receipt must commit before reactions become eligible. Move the exact original under its effect key and flush before ACK. An unconfirmed rename may reopen at either name. Missing at both names is not success. A proven durable successor is left intact. Only the subsequent ReleaseLease step may discard the matching archive. |
| `EffectProgress`, `EffectWake`, `WakeOnlyAfterReceiptProjectionLease` | `turn_finalizer/native_effects.rs`, `turn_orchestrator/queued_head/v2/retained.rs:217–283`. Verify original and ordered followers before clearing their terminal stamps. A superseded projection or durable clear does not authorize a wake. This scenario models a primary. An Observe ACK does not retire the primary. |
| `CommitClearFence`, `CommitFirstOutcome`, `ClearRetainedEffects`, `ClearRemove`, `ClearSelector`, `ClearHostAck`, `FinishClear` | `commands/control.rs:622–635` routes native clear into `commands/control/native.rs` (`settle`, `commit_verified_clear_host`). The committed capture fixes removal identities. Preserve prior Executed effects, and count exact removals. The selector and host are proved separately; the owner clears memory under the same transition before the last host ACK admits a successor. `dispatched_sessions/rotation_selector.rs:30–69,207–305` serializes the write with the clear boundary. Unknown is not a confirmed count. |
| `UsePermit`, `StalePermitNeverControlsSuccessor`, `StopRequiresVerifiedEnd` | `queue_io.rs:90–143,228–281` handles selected and batch cancellation. `turn_finalizer/native_control.rs` checks the captured foreground before use; `turn_stop/codex_stop_delivery.rs:416–425` and `herdr_terminate.rs:509–521` enter control through the common claim. `control.rs:513–558,637–671` separates authorization from evidence of termination. |
| `SourceHandoff`, `SourceReleaseIsExact` | `herdr_terminate.rs:682–703`, `turn_finalizer/native_effects.rs:303–347` seal A's exact execution and EOF prefix. `boot.rs:108–154` and `store.rs:376–418` resolve the committed route for acquisition. `turn_finalizer/native_effects.rs:189–267` reopens the prefix, stages B's exact grant, commits A's release, then binds B. In `src/services/turn_orchestrator/native_settlement/state.rs`, `release_route` uses `closing_ordinals` to forbid release over outstanding debt, and `bind_route` sets B's floor to the checkpoint. |
| `SourceNext`, `SourceReceipt`, `NoPriorReceiptAfterHandoff` | `router/message_handler/provider_dispatch/owner_input/native_input.rs의 recover`, `turn_finalizer/active_supply.rs:394–408`, `turn_finalizer/native_effects.rs:290–301` resume the staged grant. Ordinary receipts use `src/services/turn_orchestrator/native_settlement/state.rs` (`ChannelStore::record_exact_receipt`) and `src/services/turn_orchestrator/native_settlement/store.rs` (`ChannelStore::check_source_owner`) in the channel store, not a cross-channel receipt lock. A cannot take a late receipt after releasing. B cannot claim A's prefix. |

The source case represents one transcript. A owns the row starting at 1;
its seal is at 2. A grant names B's exact attempt, beginning at the checkpoint,
and digest 1. Digest 2, an earlier start and a different target are negative
choices. Closing and reopening preserves both channel snapshots at each commit
boundary. A staged grant is not a receipt right. The projection case permits one
crash between the receipt and lease steps. Before the durable projection ACK,
a surviving exact archive can still prove retirement. After it, even a crash
after discard leaves the ACK as evidence. The boot case abstracts stopped
writer and root ownership as entry proofs; it does not run a real process join.

Runtime evidence is separate. The boot fixture
`candidate_boot_keeps_custody_without_accepting_unconfirmed_activation`
covers a broken queue, preserved unsubmitted bytes, forward recovery and a
damaged channel next to a valid one. The R1–R3 fixtures above exercise the
fsync latch, PG row wait and shared transcript, respectively.
`native_effects_db_wait_and_late_ack_isolated_pg` covers retirement replay;
`late_native_completion_does_not_overwrite_a_same_turn_successor_pg` checks
the SQL write. The model does not run Rust, PG, the Discord gateway, a host
or E-50. It does not prove delivery after a network failure.

On 2026-12-14 the repository checker ran only the six ChannelSettlement
configurations against model blob `97ac273fba9c61b6939160649299cd0a6c4040f6`
using the pinned TLA+ tools 1.7.4. All 34 TLC runs completed in 96.0 seconds
(exit 0). All three After configurations reported no violation. The channel,
store and drain Before cases reproduced exactly 15, 7 and 4 listed failures.
The expectations file is unchanged.

## 상태 차트

Refs #9054. The entry-point census below uses the source at `ca9f4232143b`.
The held case models a retained follower and a second input that belongs to the successor.
The primary's own cancellation and receipt protocol remains in the Clear and Effects cases.

| file:line | Values and actions in the held case |
|---|---|
| `src/services/discord/herdr_terminate.rs:343,801,938,954,983–1015` and `src/services/discord/native_owners.rs:202–244` | A verified end retires the host and seals sources. The clear episode or a claimed primary gets a driver. An unrelated follower has neither claim. |
| `src/services/herdr_launch.rs:988`, `src/services/herdr_launch/retire.rs`, `src/services/discord/session_idle_cleanup.rs:568` | Other Herdr callers retire a hosted execution. Retirement itself does not acknowledge any held input. `src/services/tui_o/writer/agy_delivery/producer.rs:308` retires agy outside native clear. |
| `src/services/discord/runtime_bootstrap.rs:41,338`, `src/services/discord/runtime_bootstrap/recovery_flush.rs:57`, `src/services/discord/runtime_bootstrap/native_input.rs:52–59` and `src/services/discord/runtime_bootstrap/queued_recovery.rs:27–29,73,118–131` | Both boot paths enumerate queue and owner channels. A restart can reload the same execution or a successor. |
| `src/services/turn_orchestrator/native_settlement/boot.rs:118,425`, `src/services/turn_orchestrator/native_settlement/store.rs:124,919–937` and `src/services/turn_orchestrator/native_settlement/state.rs` (`obligation`, `Budget::prune`) | Opening advances the store epoch. OutcomeCommitted requires effect debt. Both unsettled phases survive pruning. Store epoch alone proves no host change. |
| `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:217–245` and `src/services/turn_orchestrator/native_settlement/state.rs` (`ChannelStore::retain_native_custody`, `ChannelStore::recover_no_first_keys`) | Re-adopt the queue and retain unresolved keyed originals. The previous-epoch abandonment rule covers Planned and Bound only. |
| `src/services/discord/turn_finalizer/active_supply.rs:45–59,112–132,615–658` | Boot runs progress. Ended control targets are cancelled. Other Keyed inputs retry source binding. OutcomeCommitted resumes its next effect. |
| `src/services/discord/commands/control.rs:627`, `src/services/discord/commands/control/native.rs:53` and `src/services/discord/commands/control/native/settlement.rs:253–310,360–380,419,442,486,503` | Explicit clear and resume read the episode and canonical host. A different execution or a retired one can prove an end. A matching live nonce must stay protected. Clear captures held groups outside the active episode. |
| `src/services/turn_orchestrator/queued_head/v2/clear.rs:309–373,471–495` and `src/services/turn_orchestrator/native_settlement/control.rs:242–320` | An exact original listed as settled requires CleanupDone or Retired. Otherwise the fence refuses ControlMismatch. |
| `src/services/turn_orchestrator/native_settlement/state.rs` (`AttemptPhase::apply`) and `src/services/turn_orchestrator/native_settlement/effects_and_delivery.rs` (`apply_effect`, `apply_outcome`) | Keyed can commit a control outcome. OutcomeCommitted retains its first outcome. A pending withdrawal can emit a notice. ObserveAck completes follower cleanup before retirement. |
| `src/services/discord/turn_finalizer/native_effects.rs:385–448,507–510,538–547,660–690` and `src/services/turn_orchestrator/queued_head/v2/retained.rs:246–276,324–350,380–408` | Settlement replaces held originals with terminal identities. A queue retry would reissue an input. Withdrawal sends a notice. Neither effect is permitted during stale cleanup. |

## #9737: same-channel out-of-order initial binding

Code baseline: `75c328c256a0c383fc69c1698d2e289191ce7ab9`.
The initial route floor is a channel ownership boundary, not the offset of
the first attempt that happens to bind.

| Entry point at baseline | Transition |
|---|---|
| `src/services/discord/turn_finalizer/native_binding.rs:222–239,394–395,423–425` | The keyed PreSource at offset 0 can defer its bind until the first row exists. An Existing attempt binds immediately. |
| `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:98–111` | Preparation, including that bind, precedes the leaf's modal NotSent decision. |
| `src/services/turn_orchestrator/native_settlement/state.rs:143–146,1457–1515` | With no predecessor, create serial 1 at floor 0. An earlier ordinal may bind beneath the latest ordinal without replacing it, but cannot bind beneath the route floor. The released-owner branch still sets the floor to `from.through`. |
| `src/services/discord/turn_finalizer/active_supply.rs:942`, `src/services/tui_o/writer/input_facts/native/receipt.rs:199–215` | Progress retries the deferred bind. A ticket without matching binding proof must still hold its receipt; a specific attempt's own offset is also checked. |
| `src/services/turn_orchestrator/native_settlement.rs:825–846`, `src/services/turn_orchestrator/native_settlement/store.rs:909–931` | Receipt admission checks the exact row's owner and source range, and the channel route independently. |

The new `BindingCaseSpec` isolates two scenarios: `SameChannelOutOfOrderBind`
and the unchanged `SourceNext` cross-channel handoff. In the former, ordinal 1
is already Keyed without source binding at offset 0; ordinal 2 starts
Planned at offset 2 (an abstract positive byte offset). Either may bind first.
The later attempt may key or become NotSent after binding. The model holds
the source and channel identities fixed, abstracts authenticated candidate rows
and checks their lower bounds. A successful earlier bind changes the attempt's
phase data without lowering the route's latest ordinal.

| Rule | Before | After |
|---|---|---|
| `InitialRouteFloorIsZero` | RED | GREEN |
| `AttemptOffsetGuardsOwnReceipt` | GREEN | GREEN |
| `LatestRouteBindingPreserved` | GREEN | GREEN |
| `SourceReleaseIsExact`, `NoPriorReceiptAfterHandoff` | GREEN | GREEN |
| `EarlierPreSourceEventuallyBindsAndReceipts` | RED | GREEN |

Liveness assumes the earlier source and row evidence are available for
verification and the applicable actions are weakly fair: earlier bind,
later key/refusal decision and earlier receipt. It does not make a missing,
foreign or unverified source admissible. NotSent keeps a route binding but
does not authorize a receipt. Closing/reopening in the separate handoff case
retains the handoff floor. The model does not exercise a pre-existing
persisted wrong initial floor, real storage, Discord or provider readiness.

### Scoped TLC evidence

2026-12-23, pinned TLC 1.7.4 (JAR SHA-256
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`).
Only `ChannelSettlementBindBefore.cfg` and `ChannelSettlementBindAfter.cfg`
were checked through `scripts/ci/statecharts_tlc.py::check_cfg`, with
the fairness precheck and one worker. The other configurations were not run.
The two new configurations match the per-model expectations (final `STEP_RC=0`).

| Configuration and check | Generated / distinct | TLC exit |
|---|---:|---:|
| BindBefore, all safety rules | 10 / 9 (stopped at counterexample) | 12 |
| BindBefore, remaining safety rules | 124 / 78 | 0 |
| BindBefore, liveness alone | 124 / 78 | 13 |
| BindAfter, all safety rules | 152 / 94 | 0 |
| BindAfter, liveness alone | 152 / 94 | 0 |

Before's safety counterexample chooses ordinal 2 first: serial 1,
floor 2, earlier attempt still Keyed and unbound. The liveness trace
allows ordinal 2 to receipt row 2 while ordinal 1 remains unbound forever.
For the actual modal case, a separate temporary probe restricting the
later decision to NotSent gave the same liveness failure (108 / 66 states,
exit 13): late bind, NotSent, infinite stuttering with earlier unbound.

Non-vacuity probes on temporary copies of the same model:

- After, restrict a late-first schedule to deciding the later attempt before
  binding the earlier one. Negating the reachability of earlier Receipted
  with later NotSent fails as expected (82 / 59 states, exit 12). With later
  Receipted, the analogous probe fails with rows `<<1, 0>>` and `<<2, 2>>`
  (106 / 73 states, exit 12). Both retain serial 1, floor 0 and latest ordinal 2.
- After, negate reachability of the successor's receipt at handoff floor 2.
  The witness contains both the prior row and the successor row at 2
  (133 / 85 states, exit 12).
- After, remove only the per-attempt lower-bound guard in
  `RecordBoundReceipt`. The mutant violates `AttemptOffsetGuardsOwnReceipt`
  when ordinal 2 takes row 0 (56 / 43 states, exit 12). Lowering the
  initial route floor alone is therefore not sufficient to bypass a
  resumed attempt's own offset.

These probes are not added to CI configurations. Rust regression and E2E
execution are separate evidence from TLC and were not run in this lane.

## Confirmed restart or global stop with retained followers (#7583, #8540)

The held case covers a follower and its successor. A confirmed restart owns the
decision for the old execution. A primary, an already committed outcome, a live
successor and an explicit stop or clear keep their existing settlement paths.
The queue model starts its recovery case at the durable return decision. Global
stop sends every busy native execution through the same exact verified-ended
transition, even if no pasted input exists. Idle native executions are retained;
agy uses its existing stop path and is outside this native model. A returned
original may be queued while stopped; only resume permits its next start.
There is no restart greeting. The crash window after termination but before
durable return remains outside this case. In particular, this model does not claim recovery of an
unrecorded return decision after a crash.

| Transition | Entrances and code locations under `src/services/` |
|---|---|
| HeldEnter | `discord/commands/restart.rs:306,346,367,392,405,448` handles slash and text restart and terminal moves. `discord/commands/restart/herdr.rs` (`terminate`) and `discord/herdr_terminate/restart_recovery.rs` (`end_exact`, `apply_restart`) run the same postlude on recovered and newly confirmed ends. |
| HeldEnter on global stop | `discord/global_stop.rs:92–158` (`apply`) stops grants and selects candidates; `discord/global_stop.rs:14–60` (`end_busy`) checks busy/retired-debt evidence under the existing restart gate and calls `discord/herdr_terminate/restart_recovery.rs:296–309,391–419` (`terminate_restart`, `apply_restart`) without a greeting. The existing five-second reconciliation revisits active executions and unfinished exact retired debt while stopped. |
| HeldResume, HeldStart | `discord/global_stop.rs:92–109` (`apply`), `discord/grant_fence.rs:30–45,63–74`, `discord/queue_dispatch/kickoff.rs:46`, and `discord/queue_io/input_owner/drive.rs:690–704,720` suspend new admission before return and permit the existing queue kickoff on resume. |
| HeldEnter on greeting recovery | `discord/router/message_handler/provider_dispatch/start_failure.rs:83` enters `discord/commands/restart/herdr.rs` (`seed_permit`) for detached or still attached retired executions. |
| HeldRecover | `discord/turn_finalizer/active_supply.rs` (`restart_ended`, `settle_switched`, `recover_channel`), driven by the channel writer's one-second check while an attempt is unfinished, and `turn_orchestrator/native_settlement/state.rs:2032` select untold followers by execution nonce before ordinary cleanup. The live gate and `turn_orchestrator/queued_head/v2/source_admission/restart_seed.rs:53` protect the handoff during recovery. Explicit clear still owns its cancellation. |
| Returning, answered or posted | `discord/turn_finalizer/native_terminal.rs:24` reads through verified EOF. Absence or silence permits return. When the same transcript shows that the turn holding the follower ended with an answer, `settle_answered` in `discord/turn_finalizer/active_supply.rs` commits that outcome and nothing is posted. Any other output or failed verification leads to a referenced reply and `discord/turn_finalizer/native_control.rs:15` cancels the old attempt. |
| BootRequeues | `turn_orchestrator/native_settlement.rs:333` records the return before moving the original. `turn_orchestrator/native_settlement/state.rs:2046,2060,2183` finishes it immediately, after worker failure at `discord/queue_io/input_owner/effect.rs:93`, or at boot from `discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:321`. `turn_orchestrator/queued_head/v2/retained.rs:589,856` preserves the protected unit and greeting and recognizes an already queued copy. |

`ChannelSettlementHeldAfter.cfg` checks that only a silent restart or global
stop can queue once, that an answered follower neither queues nor posts, and
that only the remaining restart or global stop cases post. `HeldGlobalStopScope`
also distinguishes an idle native execution from both kinds of busy native
execution (with and without a follower). `HeldPauseStopsStart`
also checks that a returned global-stop original cannot start until resume;
`GlobalResumedEventuallyStarts` checks eventual start after resume under the
existing queue progress fairness assumption. The posted reply in the non-return case remains a loss notice for the original,
not a restart greeting. Eventual cleanup requires one of
these outcomes for every eligible follower. `InputOwnershipC.cfg` checks the
returned original with the existing duplicate and silent loss invariants.
For the #8540 extension the targeted `ChannelSettlementHeldAfter.cfg` TLC run
generated 5,736 states and found 3,588 distinct states; both temporal
properties passed and the run exited 0. Three temporary mutants independently
failed: ending an idle execution violated `HeldGlobalStopScope` (exit 12,
271 generated/271 distinct); excluding busy executions without followers
violated the same invariant (exit 12, 541/541); removing the paused-start
guard violated `HeldPauseStopsStart` (exit 12, 2,570/2,480). The mutant
models were not retained. Rust and live provider validation are separate and
were not run.
