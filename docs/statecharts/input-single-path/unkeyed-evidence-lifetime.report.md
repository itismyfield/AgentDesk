# Unkeyed evidence lifetime (#8720)

Model: `UnkeyedEvidenceLifetime.tla`, written against `29c34199f8` (Keep), the departure-only fix (Departure) and this branch (Fixed).

The queue owner keeps one no-key rollback record per pre-key held attempt (`unkeyed_attempts`).
Native boot restore reads it to settle the exact attempt's native record when that record never received its no-key mark.
The original can leave the queue before that mark lands: `remove_control` releases custody when the record fails and leaves it to `record_not_sent_later` or boot.

| Config | Mode | Broken rules |
|---|---|---|
| `UnkeyedEvidenceLifetimeKeep.cfg` | evidence outlives its original by a 24 h clock window | `BootProofWhileUnsettled`, `GoneAfterLaterCommit`, `EventuallyForgotten` |
| `UnkeyedEvidenceLifetimeDeparture.cfg` | the commit that takes the original out forgets it | `BootProofWhileUnsettled` |
| `UnkeyedEvidenceLifetimeFixed.cfg` | a commit forgets it once the original is out and the exact attempt's native record no longer awaits its no-key mark | none |

- Keep: a new turn commit or a clear after the original left keeps the record (the claude-tui E2E incident, gen 791), and the clock can drop it while the native record is still open.
- Departure: cancelling or clearing the original before the no-key mark lands drops the only proof, so the next boot treats the attempt as unsettled.
- Fixed: `Owner::commit` keeps a record while its original is in `items` or `Registry::awaits_native_no_key` holds for its exact key (`v2/unkeyed.rs` `forget_departed_unkeyed_attempts`).

## Entry points

| Path | Code | Lifetime effect |
|---|---|---|
| Record | `v2/unkeyed.rs` `remember_unkeyed_attempt` | appended, at most 64 per original |
| Pre-key hold | `v2/retained.rs` `hold_not_sent` | records the exact attempt, then commits |
| Forget | `v2/unkeyed.rs` `forget_departed_unkeyed_attempts` from `v2/commit.rs` `Owner::commit` | drops a record whose original left and whose native record is closed, settled, keyed or gone |
| Native state | `history/v2/native.rs` `Registry::awaits_native_no_key` | open while the settlement has no outcome, no `not_sent`, no `any_key` and cleanup is incomplete; an unreadable registry counts as open |
| Delivery | `v2/retained.rs` settle | original leaves, forget runs in the same commit |
| Cancel | `v2/control.rs` `cancel` | original leaves, forget runs in the same commit |
| Clear | `v2/clear.rs` | original leaves, forget runs in the same commit |
| Boot load | `v2.rs` `Owner::adopt` | restore then commit; records with an open native record stay |
| Legacy migration | `v2/migration.rs` | starts empty |
| Consumer | `v2/actor.rs` `proves_not_sent` | exact key lookup |
| Native boot | [native_restore (묶음 A 기록)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_restore.rs) `owner_proves_not_sent` | settles the native record from the proof; the next commit then drops the proof |
