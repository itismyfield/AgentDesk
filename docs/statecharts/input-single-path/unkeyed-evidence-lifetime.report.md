# Unkeyed evidence lifetime (#8720)

Model: `UnkeyedEvidenceLifetime.tla`, written against `29c34199f8` (Keep) and this branch (Fixed).

The queue owner keeps one no-key rollback record per pre-key held attempt (`unkeyed_attempts`).
Native boot restore reads it to settle the exact attempt's unsettled native record while the original waits.

| Config | Mode | Broken rules |
|---|---|---|
| `UnkeyedEvidenceLifetimeKeep.cfg` | evidence outlives its original by a 24 h clock window | `GoneAfterLaterCommit`, `EventuallyForgotten` |
| `UnkeyedEvidenceLifetimeFixed.cfg` | the commit that takes the original out of the queue forgets it | none |

- `BootProofWhileWaiting` holds in both: the proof stays while the original waits with its native record open.
- Keep: a new turn commit or a clear after the original left keeps the record (the claude-tui E2E incident, gen 791), and only an unfair clock step removes it.
- Fixed: `Owner::commit` keeps only records whose original is still in `items` (`v2/unkeyed.rs` `forget_departed_unkeyed_attempts`, `v2/commit.rs`).

Out of scope: a native no-key record that failed to land live and whose original then left is reconciled at boot without this proof, as before once the window had run out.
