# Home-node loopback mailbox

Code snapshot: `300f8cf9d4376c205b708abe5b6248451a6fdd7b`. [Chart](remote-mailbox.chart.mmd) and [model](RemoteMailbox.tla).

One row represents one original Discord message. A committed attempt is the fence, not a renewable lease. The two progress identities model distinct text digests. Repeated progress and duplicate finals do not create new obligations. An HTTP response need not precede a callback. The first committed final or failure owns the sole terminal outbox ID.

| Transition | Production action |
| --- | --- |
| Init | `src/services/discord/router/intake_gate/remote_agent.rs:6` accepts authorized input; `src/services/remote_agent_mailbox/store.rs:15` commits one request for that Discord ID. |
| Claim | `src/services/remote_agent_mailbox/loopback.rs:123,80` starts only the local home listener and pump. `store.rs:76` takes the matching unstarted rows and records the attempt before network I/O. |
| Accepted / Rejected | `loopback.rs:54` performs one bounded POST. `store.rs:192` commits acceptance or a failure notice unless progress or final already resolved the race. |
| Progress / Final / Duplicate | `loopback.rs:12,35` admits loopback callers. `store.rs:218` serializes callbacks under a row lock, checks the deadline and suppresses repeats. |
| Unknown / Timeout | `store.rs:192,263` handles ambiguous HTTP outcomes, the 30-second abandoned-attempt fence and deadline expiry. `store.rs:121,152` links the channel notice and settlement in the same transaction. A rollback leaves the original fence intact. |
| Reserve / QueueAnswer | The publication transaction reserves the entire batch under one lock. A final answer uses its original request without spending publication quota. |
| BeginPart | `src/server/outbox_actionable_delivery/routing_notice.rs` checks the destination and persists intent under the current outbox lease. |
| Receipt | A POST receipt or matching Discord history advances the stored prefix. Losing the process stutters at the durable state. |

The model follows one request and one three-part batch, which may start independently of the request. The original controls still target HomeOnly, NoResend, AtomicNotice and OneAnswer. The four additional controls skip a confirmation (Prefix), start a later part without evidence (InOrder), reserve twice (Quota), or change the channel (BoundDestination). Quota models one reservation. The database test covers transactions competing for the remaining rolling allowance.

Weak fairness assumes that the expiry worker and database eventually run. It applies only to request resolution. A missing or deleted Discord message can leave delivery unconfirmed indefinitely. The model abstracts away HTTP timing, worker leases and provider behavior.

Agent questions (#9573) use the same states and transitions. `ask` in `src/services/remote_agent_mailbox/store.rs` replaces the Discord message as Init, and the settled row itself is the durable obligation: it has no outbox ID, and the caller reads it by request ID. The model does not cover that read.
