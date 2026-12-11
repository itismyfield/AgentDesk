# Native settlement: Before model (native-redesign P1)

Code SHA: `4c3b982d0c52e4b3f5da41d3cf768b27ceb566ff`.

This is the Before half of `ChannelSettlement.tla`, the central model of the native settlement
redesign (`design-native-redesign` §2.7). It shows the current structure. P2 adds the After
configs (one owner per channel, I/O outside the state lock, no native work in the shared
finalizer).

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

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| cfg | Expected | Result |
|---|---|---|
| `ChannelSettlementBefore` | `NoCrossChannelIoWait`, `NoCrossChannelDbWait`, `ClearCountKnown`, `NoNotSentRival`, `NoFalseInputNotSent`; liveness `IndependentChannelEventuallySettles` | RED as expected, 9.2 s (7 TLC runs) |

`NoOvertakeUncommitted` holds today: the same channel's next event waits behind the shared lock,
too. The After configs must keep it while the cross-channel rules hold.

## Counterexamples

- R1: `c1` takes the lock (`Lock`) and stalls in fsync (`StallIo`). `c2` arrives and waits in
  `Want` for as long as `c1` is stalled. The `/clear` on `c2` meanwhile gets `ClearBusy` and
  answers `count_unknown`.
- R2: `c1` and `c2` commit and submit their cleanups. The actor takes `c1` and stalls in its DB
  write (`StallDb`). `c2` stays `Queued`.
- R3: the receipt of the writer-confirmed attempt is refused because the NotSent sibling still
  counts as a rival (`collision::rival`). A notice says the input was not sent.

## Code mapping

| Model | Code (at the SHA above) |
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
the real paths; every test is `#[ignore = "native-redesign RED — GREEN at P6"]`:

| Trace | Test |
|---|---|
| R1 + `/clear` | `r1_shared_history_publish_latch_of_one_channel_holds_no_other_channel` |
| R2 | `r2_finalizer_db_wait_of_one_channel_holds_no_other_native_settlement_pg` |
| R3 | `r3_not_sent_sibling_never_contests_the_absorbed_attempt_across_restart_pg` |
| cost | `handler_cost_and_latch_are_independent_of_another_channels_passive` |
