# Injected-frame retention and per-channel views

Model code SHA: `6dd98b294fa2a2a13b2adcb73fb8a5bbcf5f210d` (before: `c0cfd9fa12`).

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
| `EventuallyPruned` | liveness | An entry meeting the deletion rule is eventually gone, so the file stays bounded. |

Deletion rule (`Retirable`): a passive entry (settled, abandoned, or keyless V1 evidence) with no
open native settlement, whose transcript is gone, or is idle for the retention window and read by no
live entry. A path-less entry goes once it has been retired for the window.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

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

## Code mapping

| Model | Code |
|---|---|
| `Inject` | `Registry::prepare` / `bind` (`history/v2.rs`) |
| `Settle` | `Registry::project` moving live/planned to passive (`history/v2.rs`) |
| `Restart` | `native::boot_records` (open settlements, `!cleanup_complete`), fresh `Registry::at` |
| `PruneEntry` (`survival`) | `Snapshot::prune_retired` in `history/v2/retention.rs`, run by `Registry::prune_due` inside a blocking transaction at most hourly |
| `Protected` | transcripts of live entries, planned sources and passive entries still owned (queue-retained or an open settlement) |
| `Invalidate` (`channel`) | `channel_views::Views`: results keyed by item digest, revisions by channel digest (plus open stored barriers) |
| `ReadView` | `Registry::native_classification_for_channel`, `native_classification_revision_for_channel` |

## Entry points of `injected_frames.json` (scope of the model's variables)

| file:line | value / action |
|---|---|
| `history.rs:108-122` | `path()`: `runtime/injected_frames.json` |
| `history.rs:131,140` | V1 readers over a V2 file (`unscoped_store`, `append_store`) — match by path and file id |
| `history.rs:169` | `keyless::update`: non-scoped V1 writer (blocking transaction, prunes) |
| `history.rs:330-356` | `known()`: class-hash match over every kept frame (`compat::known_v2`) |
| `compat.rs:190`, `screen.rs:63` | screen frames: live and queue-retained entries only |
| `v2.rs:259-357` | `locked()`: blocking writer transaction; prune hook and confirmed-stamp record |
| `v2/native_control.rs:427-470` | non-blocking control transactions (no prune); confirmed-stamp skip of directory flush |
| `v2/native.rs:218-270` | `boot_records`: open settlements only |
| `v2/native.rs:513-560` | evidence / classification views and revisions |
| `native_supply.rs:201` | per-channel revision compared before reusing a channel snapshot |
| `native_restore.rs:405`, `orphan_sweep/intake.rs:308` | boot/restore handles (`Registry::at`) |
| `native_input_custody.rs:127` | boot custody (`boot_records`) |
| `busy_inject.rs:255`, `human_frame.rs:136,152` | `known()` text judgement |
| `input_notice_memo.rs:31,43` | `known_token()` memo |

## Safety boundary

- A session idle past the window keeps its reader, but the reader judges only rows appended after its
  offset; a restart replays only in-flight turns, whose entries are live and protected. A resumed
  session writes its transcript, so its mtime is fresh again before any new frame is judged.
- Path-less entries (a planned attempt never bound, keyless evidence without a path) are matched only
  by `known()`'s text hash; the V1 readers compare paths and never match an empty one. They are
  stamped `retired_at` on the first prune pass and go after the window.
- Other channels' non-barrier registrations no longer fail a channel's cached snapshot until that
  channel's own registrations change; open stored barriers stay strict for every channel.
