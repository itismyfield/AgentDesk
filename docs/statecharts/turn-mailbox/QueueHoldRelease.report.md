# QueueHoldRelease (#8997 K05 S1a)

The model follows one queued input or leased dispatch marker through one blocking episode. It has no periodic queue scan. A release can race durable restoration, arrive in stages, or complete during a listener outage. A dirty signal asks for reconciliation rather than permission to dispatch. The scheduler consumes the queue front once; further notifications cannot consume it again.

| Source | Evidence and implementation boundary |
|---|---|
| Open route | After restore, `intake_dispatch/admission.rs::watch_route` subscribes before checking the committed row. Migration 0242 signals the channel at terminal update; `pg_wakeup.rs::Hub::wake_all` closes the reconnect gap. |
| Pending route | Only a live local owner outside authority opt-in may use the existing pre-claim deadline. The wake re-enters admission, which still requires the pending-row CAS. |
| Replay lookup | `admit_after_remote_check` classifies an unreadable receipt as transient. Existing `boot_custody::watch_transient` owns retries after durable restore. A protected source is not released. |
| Hosted promotion | `queue_dispatch/kickoff.rs::take_ready_queue_head` checks readiness before dequeue. Watcher exit and the nameless finalizer use `kick_released_hosted_queue`; a lease, row or newer turn still blocks. |
| Server | `herdr_reader.rs` reports the demanded endpoint's answer to `herdr_server_replaced.rs::observe_demand`. Replaced servers go through recovery, not an unconditional dispatch. |
| Cancel | `inflight/row_removed.rs::when_removed` races unlink against registration. The completion listener and `zombie_foreground_release.rs::resume_cancelled` recheck the same cancelled owner, the row and host evidence. |
| Terminal | A mailbox release alone is not an eligible projection. The completion listener still waits for QueueEligible; an already proved cancelled release issues a direct scheduling event. |

Weak fairness assumes that the required evidence eventually arrives, a dropped listener eventually reconnects and a granted task runs. Permanent failures, exhausted retry budgets, a replacement owner and lost durable storage are not progress claims. The model treats the scheduler slot as a coalescing boundary; it tests neither wall-clock time nor the number of low-level notifications.

| Configuration | Backstop | Expected | Observed (TLC 1.7.4, two runs each) |
|---|---|---|---|
| QueueHoldReleaseBefore.cfg | none | EventuallyStarted violation | RED: EventuallyStarted |
| QueueHoldReleaseAfter.cfg | none | Fenced, UniqueKick, Preserved, EventuallyStarted | GREEN |

Only these two configurations were selected. The expected-result check returned `STEP_RC=0`. The existing slow worker and supervisor remain for other sources until S1b.
