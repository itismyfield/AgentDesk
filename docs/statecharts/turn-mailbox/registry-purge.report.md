# Turn mailbox registry purge

Baseline fbc47de6093e1f2620e23243d7f6dbed975c17c9.

An idle actor can close before the task that requested its purge can unlink it. A new input resolved in between sees the closed actor. The Before configuration runs this sequence with a single submission.

The Atomic configuration models the actor verifying idle work and unlinking its registry entry while holding the entry write lock. Admission arriving after a purge is queued waits for the actor to finish the transition, then resolves the current entry. Admission that wins first marks the old actor busy, causing the purge to refuse. The model tracks a single channel and input. The Rust actor gate protects previously captured handles, and the registry compares mirror identities when unlinking signals.

| Configuration | Rules broken in TLC |
| --- | --- |
| RegistryPurgeBefore | RegistryExposesOnlyLiveActor, InputNeverRefused, PendingEventuallyAccepted |
| RegistryPurgeAtomic | None |

Scoped TLC run on WSL passed 2/2 configurations.
