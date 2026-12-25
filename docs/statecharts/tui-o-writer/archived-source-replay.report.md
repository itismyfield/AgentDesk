# Settled replay and retired source startup (#8677)

Code SHA: `bf0510acde736e0046867b99f3b12ebaf0c47f22`.
`ReplaySpec` extends `WriterArchivedSource.tla` without changing `Spec`, `BootSpec`,
or their 17 configurations. The TLC run below covers only the seven replay configurations.

The initial archive has a previously posted unit, an unresolved hole, and a previously
excluded unit. The model uses ordered unit numbers instead of byte offsets. The cursor
backfill is a one-time proof of a scanned prefix and its holes, not another commit for
a live post. Captured units and ledger outcomes survive a crash; in-memory derivation
and preparation do not. If a post already reached the external history, recovery can
settle it without another send. One verified stable-path growth adds a tail unit.
Both reader modes recover retired cursors without opening the original. A native
cursor retains the identity, covered offset and prefix digest, not a live projection.
A matching registration or open barrier can appear after an empty snapshot. Only
verified bytes can seed the analysis; a failed reopen leaves the cursor available
for retry. Regrowth independently verifies the prefix before consuming the tail.
Shrink, replacement, segment identity, physical offsets and the distinction between
daemon restart and rollback are product-level checks.

| Model action | Product responsibility |
|---|---|
| `ReplayRecover`, `ReplayBackfill` | `src/services/tui_o/store/spool.rs` recovers the captured spool and validates a replay proof; `src/services/tui_o/writer/rotation/readers.rs` derives missing work and can backfill safe closed history once. |
| `ReplaySnapshot`, `ReplayRestoreSeed`, `ReplaySettleNative` | `src/services/tui_o/writer/rotation/owe.rs` resolves the binding before a seed exists. `src/services/tui_o/writer/rotation/owe/deferred.rs` checks membership against the source and devices. A channel-wide barrier can also require the latest binding's idle proof. The existing observation and recheck decide settlement. |
| `ReplayPrepare`, `ReplayRemotePost` | `src/services/tui_o/writer/deliver/prepared.rs` prepares and recovers delivery against existing external receipt history. |
| `ReplayCommitSettled` | `src/services/tui_o/store/ledger.rs` appends the terminal outcome and optional settled coordinate together; a partial image attempt does not settle its unit. |
| `ReplayGrow`, `ReplayReopenVerified`, `ReplayCaptureSync` | `src/services/tui_o/writer/rotation/idle_reader.rs` observes the path; `src/services/tui_o/writer/rotation.rs` restores a reader only on verified growth and resumes the durable tail. |

```mermaid
stateDiagram-v2
    [*] --> RecoverCapturedSpool
    RecoverCapturedSpool --> VerifyOrBackfillPrefix: replay holes and tail or scan once
    VerifyOrBackfillPrefix --> WatchRetiredPath: persist verified proof and keep obligations
    WatchRetiredPath --> WatchRetiredPath: settle one unit atomically
    WatchRetiredPath --> VerifyNativePrefix: matching input or open barrier
    VerifyNativePrefix --> WatchRetiredPath: unavailable or changed
    VerifyNativePrefix --> SettleNative: verified seed
    SettleNative --> WatchRetiredPath: current evidence accepted
    WatchRetiredPath --> ResumeVerifiedTail: same source grows
    ResumeVerifiedTail --> RecoverCapturedSpool: crash
    WatchRetiredPath --> RecoverCapturedSpool: crash
```

| Replay config suffix | Observed safety violation | Observed liveness violation | Witness |
|---|---|---|---|
| `After` | — | — | Recover the hole, settle native input debt and send the new tail at most once. |
| `Before` | `NoRetiredBootOpen` | — | Cold recovery opens a native retired original. |
| `SplitMut` | `NoHalfSettlement` | — | Post a unit and expose its terminal row without its coordinate. |
| `HoleMut` | `NoLostDebt` | — | Persist the old hole, crash, then fail to read it on the next recovery. |
| `WatchMut` | — | `RetiredGrowthEventuallyResumes` | Source grows while the watch's resume action is disabled. |
| `SeedMut` | `NoLostDebt` | `RetiredGrowthEventuallyResumes` | Native recovery drops the deferred cursor, leaving no route to restore pending evidence or resume growth. |
| `BackfillMut` | `NoLostDebt` | — | The first prefix checkpoint covers an open old hole without recording it. |

Two crashes are permitted, including between remote post and terminal append.
After the last crash, weak fairness covers recovery, backfill, verified reopen, capture,
native seed restoration and settlement, and per-unit prepare, post and commit. Neither
a new registration nor file growth is forced. `NativeDebtEventuallySettles` in `After`
assumes a readable, authentic prefix and conclusive evidence. `NoLostDebt` requires
either a reconstructible cursor or a seed whenever such a debt is pending online.

TLC 1.7.4, `scripts/ci/statecharts_tlc.py`, one worker, replay configurations only:
**7/7 matched, 0 incomplete, STEP_RC=0**. Negative configurations must fail their
named checks. Rust tests and operational measurements were not run here.
`restart_replay_host_tests.rs` checks the number of active originals opened and
the recovered bodies. `archive_boot_tests.rs` checks delayed membership and barrier
settlement, changed-prefix rejection, restored projection and one new tail post.
Replay time and the intake reaction deadline require real restart measurements.

Recovery still validates and folds the entire ledger; these proofs skip certified spool bodies,
not ledger records. A different projection mode, binding or identity version, a missing spool
witness, or a tail reusing a durable unit key keeps the full replay path. The manifest recognizes
the exact body inode, modification time, and body length relative to the header. A verified
source refresh preserves the body lineage while changing the header and file identity; this
does not replace cold validation after out-of-band storage damage. Neither boot path uses
the retired transcript as a fallback for missing fork evidence. The child stays pending; GC
retains both sides until the lineage is usable.
