# Injected-frame retention and per-channel views
<!-- doc-path-refs: removed src/services/discord/inflight/removal/native_input_custody.rs -->

Retention code SHA: `32b4097c05a8a2ecab6ea4fc1e9977bb5be05642`.

Original model code SHA: `6dd98b294fa2a2a13b2adcb73fb8a5bbcf5f210d` (before: `c0cfd9fa12`).

`runtime/injected_frames.json` records every frame AgentDesk pasted into a native session, so
a reader can tell a transcript's user row that AgentDesk injected from one a person typed. The file
grew without bound (measured 40 MiB, 7,474 entries over 577 transcripts; 907 entries for missing
transcripts, 2,655 idle more than seven days, 1,026 without a path), and every write threw away
every channel's derived evidence view and revision.

## Rules

| Rule | Kind | Meaning |
|---|---|---|
| `NoMisjudge` | invariant | No AgentDesk frame row a reader still judges (live turn, restart replay) is missing from the ledger. |
| `ViewConsistent` | invariant | A current channel view answers exactly the ledger's entries for that channel. |
| `NoForeignInvalidation` | invariant | A write to one channel's entries never invalidates another channel's view. |
| `EventuallyPruned` | liveness | An entry that remains eligible for deletion is eventually removed. |

A missing transcript is eligible immediately once its evidence has no ledger owner. An existing
transcript also needs to have no live binding or recorded resume target, its mtime must be at least
seven days old, and the retired evidence must have had seven days
to reach the transcript. A retired path-less entry is eligible once its retention window expires.

## Original results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| cfg | Prune / Views | Expected | Result |
|---|---|---|---|
| `RetentionCurrent` | none / global | `NoForeignInvalidation`; liveness `EventuallyPruned` | RED as expected (before) |
| `RetentionAgeOnly` | age / channel | `NoMisjudge` | RED as expected (time-only mutant) |
| `RetentionSurvival` | survival / channel | — | GREEN, 2,089,261 states / 265,824 distinct |

Checker run: `PASS: 3/3 configs, 0 incomplete; elapsed 141.5s` (AgeOnly 141.5 s, Survival 51.6 s,
Current 10.3 s, each under the 300 s budget).

`RetentionCurrent` shows the counterexample: a write settles `e1` (channel c1) while c2's view is
current, and that write drops c2's view. With nothing pruned, a settled entry of a deleted
transcript stays forever. `RetentionAgeOnly` prunes the live entry of an idle transcript and the
replay after a restart judges its row as a person's input.

## Previous review repair results (TLC)

The revised model passed all three configurations in 14.8 s. The survival configuration broke no
rules. The age-only configuration broke `NoMisjudge`, and the original configuration broke
`NoForeignInvalidation` and `EventuallyPruned`, matching the expected rules.

## Code mapping

| Model | Code |
|---|---|
| `Inject` | Keyed owner attempts no longer write here (#9054): each channel's settlement store holds them. The remaining writer is the unkeyed `history/v2/keyless.rs` `register`; `Registry::prepare` / `bind` are test fixtures (`history/v2/writer_test_support.rs`). |
| `Settle` | An unkeyed entry's first native event (`history/v2/keyless.rs`). Live and planned rows of an older release stay protected and readable; `Registry::project` is a test fixture. |
| `Restart` | Replay in-flight turns and the passive rows on protected transcripts with a fresh ledger reader. A recorded reader's replay demand includes rows even if a policy deleted their evidence. |
| `PruneEntry` (`survival`) | `Snapshot::prune_retired` in `history/v2/retention.rs`. Blocking writes and the worker-local `storage.frame_evidence_prune` job share the hourly prune gate. |
| `Protected` | Live, planned, or still-owned ledger references plus runtime bindings, pending durable bindings, and Claude thread resume reservations. |
| `Detach` | `clear_tmux_runtime_binding` or dead-pane eviction removes the runtime reference. A transcript drops out of the model's reader set once its final binding or resume reference ends. A historical current source in the binding log carries no retention authority. |
| `Invalidate` (`channel`) | `channel_views::Views`: results keyed by item digest, revisions by channel digest (plus open stored barriers) |
| `ReadView` | `Registry::native_classification_for_channel`, `native_classification_revision_for_channel` |

## Entry points of `injected_frames.json` (scope of the model's variables)

| file:line | value / action |
|---|---|
| `history.rs:108-122` | `path()`: `runtime/injected_frames.json` |
| `history.rs:131,140` | V1 readers over a V2 file (`unscoped_store`, `append_store`) — match by path and file id |
| `history.rs:169` | `keyless::update`: non-scoped V1 writer (blocking transaction, prunes) |
| `history.rs:330-356` | `known()`: class-hash match over every kept frame (`compat::known_v2`) |
| `v2/reader.rs` `screen_frames`, `screen.rs:63` | screen frames: live and queue-retained entries only |
| `v2.rs:259-357` | `locked()`: blocking writer transaction; prune hook and confirmed-stamp record |
| [native_control (묶음 A 기록 L427–470)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/tui_input/human_frame/history/v2/native_control.rs#L427-L470) | non-blocking control transactions (no prune); confirmed-stamp skip of directory flush |
| `v2/native.rs:218-270` | `boot_records`: open settlements only |
| `v2/native.rs:513-560` | evidence / classification views and revisions |
| [native_supply (묶음 A 기록 L201)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_supply.rs#L201) | per-channel revision compared before reusing a channel snapshot |
| [native_restore (묶음 A 기록 L405)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_restore.rs#L405), [orphan_sweep/intake (보고 당시 L308)](https://github.com/itismyfield/AgentDesk/blob/0e60162f822bcd87ea090617775055691e3db371/src/services/discord/turn_view_reconciler/orphan_sweep/intake.rs#L308) | boot/restore handles (`Registry::at`) |
| `native_input_custody.rs` | boot custody (`boot_records`) |
| `busy_inject.rs:255`, `human_frame.rs:136,152` | `known()` text judgement |
| `input_notice_memo.rs:31,43` | memo of the frame ownership answers used by the classifier |

## Retention and validation

- A transcript can remain on disk after its ledger evidence expires. The replay invariant covers
  in-flight turns and transcripts that already have a reader or a recorded resume target.
- The first pass that sees an entry with no ledger owner stamps `retired_at`. A pass that
  observes a ledger owner clears the stamp. Both the timestamp and transcript mtime protect
  new evidence while its frame is still reaching the transcript. Path-less entries are matched
  by text hash.
- Eventual pruning assumes the worker-local maintenance scheduler runs and the ledger, binding
  records, and transcript metadata can be read. An unreadable binding snapshot or concurrent
  binding publication defers transcript-backed deletions to a later pass.
- A channel lookup rechecks open foreign barriers because their source files can change independently
  of the ledger. It reuses stored-data validation for other unchanged registrations.
