# Home-node loopback mailbox

Code snapshot: `fe69e216f08b47753b72bce678267b127ba79be0`. [Chart](remote-mailbox.chart.mmd) and [model](RemoteMailbox.tla).

One row represents one original Discord message. A committed attempt is the fence, not a renewable lease. The two progress identities model distinct text digests. Repeated progress and duplicate finals do not create new obligations. An HTTP response need not precede a callback. The first committed final or failure owns the sole terminal outbox ID.

| Transition | Production action |
| --- | --- |
| Init | `src/services/discord/router/intake_gate/remote_agent.rs:6` accepts authorized input; `src/services/remote_agent_mailbox/store.rs:15` commits one request for that Discord ID. |
| Claim | `src/services/remote_agent_mailbox/loopback.rs:123,80` starts only the local home listener and pump. `store.rs:76` takes the matching unstarted rows and records the attempt before network I/O. |
| Accepted / Rejected | `loopback.rs:54` performs one bounded POST. `store.rs:192` commits acceptance or a failure notice unless progress or final already resolved the race. |
| Progress / Final / Duplicate | `loopback.rs:12,35` admits loopback callers. `store.rs:218` serializes callbacks under a row lock, checks the deadline and suppresses repeats. |
| Unknown / Timeout | `store.rs:192,263` handles ambiguous HTTP outcomes, the 30-second abandoned-attempt fence and deadline expiry. `store.rs:121,152` links the channel notice and settlement in the same transaction. A rollback leaves the original fence intact. |
| Durable obligation | `store.rs:309` resolves ownership by outbox ID; `src/server/outbox_actionable_delivery/routing_notice.rs:66` fences the post, then `src/services/discord/outbound/manual_delivery.rs:439` uses the shared stored nonce sender. |

TLC for the normal configuration reached 17 distinct states and 27 steps. HomeOnly, NoResend, AtomicNotice, OneAnswer, BoundedProgress and EventuallySettled held. The four negative controls deliberately allow a foreign claim, a second attempt, a split notice or a second final. They must respectively violate HomeOnly, NoResend, AtomicNotice and OneAnswer.

Weak fairness of resolution assumes the database and expiry worker eventually run. A failed transaction models stuttering; the sweep can settle the still-fenced attempt. The chart ends at the durable outbox, not at Discord receipt. The model does not verify the application, a particular provider, scheduler latency or transport behavior.

Agent questions (#9573) use the same states and transitions. `ask` in `src/services/remote_agent_mailbox/store.rs` replaces the Discord message as Init, and the settled row itself is the durable obligation: it has no outbox ID, and the caller reads it by request ID. The model does not cover that read.
