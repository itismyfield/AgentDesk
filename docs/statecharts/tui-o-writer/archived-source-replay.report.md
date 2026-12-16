# Settled replay and retired source startup (#8677)

Modeling code baseline: `e3bab496024ac95203f35eb3c2e9cd6740394945`.
`ReplaySpec` extends `WriterArchivedSource.tla` without changing `Spec`, `BootSpec`,
or their 17 configurations. This report records predictions, not TLC output.

The initial archive has a previously posted unit, an unresolved hole, and a previously
excluded unit. The model uses ordered unit numbers instead of byte offsets. The cursor
backfill is a one-time proof of a scanned prefix and its holes, not another commit for
a live post. Captured units and ledger outcomes survive a crash; in-memory derivation
and preparation do not. If a post already reached the external history, recovery can
settle it without another send. One verified stable-path growth adds a tail unit.
Non-native retirement registers a path without opening the original at boot; the native
case retains seed evidence. Shrink, replacement, segment identity, physical offsets,
and the distinction between daemon restart and rollback are product-level checks.

| Model action | Product responsibility |
|---|---|
| `ReplayRecover`, `ReplayBackfill` | `src/services/tui_o/store/spool.rs` recovers the captured spool and validates a replay proof; `src/services/tui_o/writer/rotation/readers.rs` derives missing work and can backfill safe closed history once. |
| `ReplayPrepare`, `ReplayRemotePost` | `src/services/tui_o/writer/deliver/prepared.rs` prepares and recovers delivery against existing external receipt history. |
| `ReplayCommitSettled` | `src/services/tui_o/store/ledger.rs` appends the terminal outcome and optional settled coordinate together; a partial image attempt does not settle its unit. |
| `ReplayGrow`, `ReplayReopenVerified`, `ReplayCaptureSync` | `src/services/tui_o/writer/rotation/idle_reader.rs` observes the path; `src/services/tui_o/writer/rotation.rs` restores a reader only on verified growth and resumes the durable tail. |

```mermaid
stateDiagram-v2
    [*] --> RecoverCapturedSpool
    RecoverCapturedSpool --> VerifyOrBackfillPrefix: replay holes and tail or scan once
    VerifyOrBackfillPrefix --> WatchRetiredPath: persist verified proof and keep obligations
    WatchRetiredPath --> WatchRetiredPath: settle one unit atomically
    WatchRetiredPath --> ResumeVerifiedTail: same source grows
    ResumeVerifiedTail --> RecoverCapturedSpool: crash
    WatchRetiredPath --> RecoverCapturedSpool: crash
```

| Replay config suffix | Predicted safety violation | Predicted liveness violation | Witness |
|---|---|---|---|
| `After` | — | — | Recover original hole, retain all settled outcomes, and send new tail at most once. |
| `Before` | `NoRetiredBootOpen` | — | Cold recovery opens a non-native retired original. |
| `SplitMut` | `NoHalfSettlement` | — | Post a unit and expose its terminal row without its coordinate. |
| `HoleMut` | `NoLostDebt` | — | Persist the old hole, crash, then fail to read it on the next recovery. |
| `WatchMut` | — | `RetiredGrowthEventuallyResumes` | Source grows while the watch's resume action is disabled. |
| `SeedMut` | `NoLostDebt` | `RetiredGrowthEventuallyResumes` | Native boot drops seed evidence and cannot safely resume verified growth. |
| `BackfillMut` | `NoLostDebt` | — | The first prefix checkpoint covers an open old hole without recording it. |

Two crashes are permitted, including between remote post and terminal append.
After the last crash, weak fairness of recovery, backfill, verified reopen, capture,
and per-unit prepare, post and commit excludes scheduler stutter as a source of lost
growth. No fairness forces external growth. Both liveness formulas ask about enabled
progress only after the observed input occurs.

TLC, Rust, and operational timing: not run here. The product tests must separately check
byte-relative seeks across source rekey, GC, and multiple obligations per record.
Replay time and the intake reaction deadline require real restart measurements.

Recovery still validates and folds the entire ledger; these proofs skip certified spool bodies,
not ledger records. A different projection mode, binding or identity version, a missing spool
witness, or a tail reusing a durable unit key keeps the full replay path. The manifest recognizes
the exact body inode, modification time, and body length relative to the header. A verified
source refresh preserves the body lineage while changing the header and file identity; this
does not replace cold validation after out-of-band storage damage. Non-native boot never uses
the retired transcript as a fallback for missing fork evidence. The child stays pending; GC
retains both sides until the lineage is usable. Native seed deferral is a separate change.
