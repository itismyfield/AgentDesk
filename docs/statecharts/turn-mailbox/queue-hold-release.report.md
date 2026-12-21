# Queue hold release (#8997 K05)

Two messages wait behind one or two independently releasable gates. A wake is a coalesced bit, not a timer. A failed attempt spends the bit without consuming the head. A transition-lock contender can reacquire once before either dispatch. Dispatch advances the FIFO by one; M2 does not share M1's lease.

| Source | Concrete boundary |
|---|---|
| Route / replay | Committed outbox transition, PG reconnect, one local Pending deadline; transient DB reads stay with boot custody. |
| Promotion | Common readiness boundary precedes dequeue; a newly affirmative observation is a source event. |
| Herdr recovery | Demanded reader observes the recovered grant or replaced server; existing retry cap applies. |
| Cancel | Exact canceled generation, verified execution end or authorized final bridge release, and no competing guarded residue. |
| Transition lock | The waiter acquires the held channel's lock and drops it before asking the original queue to retry. |
| Dispatch lease | The last external lease drops; the actor matches the same allocation before clearing and waking. |
| Placeholder | Cleanup result or expiry of that particular retained result; a replacement invalidates its old deadline. |
| Abandon | Successful checked marker unlink precedes reservation clearance; failed unlink preserves restore authority. |
| Workspace | Settings publication or session attach, not elapsed idle time. |

| Config | Result (TLC 1.7.4) | Distinct / generated |
|---|---|---:|
| QueueHoldReleaseBefore | Expected RED, `Drained` violated: releasing the last gate after the prior attempt has no effect. | 303 / 917 |
| QueueHoldReleaseAfter | GREEN, no violation. | 300 / 916 |

The repository checker selected only these two configs and ran their fairness prechecks: 2/2 complete, STEP_RC=0.

The fault model has no periodic kickoff. Weak fairness assumes enabled releases and scheduled delivery eventually run. It does not prove that an external Discord REST failure has an observable recovery signal, that network or filesystem operations succeed, or that production matches the event mapping. The concrete fault and race tests must be checked on the Rust pool. [State diagram](queue-hold-release.chart.mmd).
