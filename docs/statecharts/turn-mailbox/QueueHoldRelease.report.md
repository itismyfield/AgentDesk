# QueueHoldRelease (#8997 K05 S1a)

The model follows one queued input or leased dispatch marker through one blocking episode. It has no periodic queue scan. A release can race durable restoration, arrive in stages, or complete during a listener outage. A dirty signal asks for reconciliation rather than permission to dispatch. The scheduler consumes the queue front once; further notifications cannot consume it again.

| Source | Evidence and implementation boundary |
|---|---|
| Open route | After restore, `intake_dispatch/admission.rs::watch_route` subscribes before checking the committed row. Migration 0242 signals the channel at terminal update; `pg_wakeup.rs::Hub::wake_all` closes the reconnect gap. |
| Pending route | Only a live local owner outside authority opt-in may use the existing pre-claim deadline. The wake re-enters admission, which still requires the pending-row CAS. |
| Replay lookup | `admit_after_remote_check` classifies an unreadable receipt as transient. Existing `boot_custody::watch_transient` owns retries after durable restore. A protected source is not released. |
| Hosted promotion | `queue_dispatch/kickoff.rs::take_ready_queue_head` checks readiness before dequeue. Watcher exit and the nameless finalizer use `kick_released_hosted_queue`; a lease, row or newer turn still blocks. |
| Server | `herdr_reader.rs` reports the demanded endpoint's answer to `herdr_server_replaced.rs::observe_demand`. Replaced servers go through recovery, not an unconditional dispatch. |
| Cancel | Abnormal bridge drop after a matching clear or missing row and stale watcher eviction submit Cancel for the captured episode. The bridge guard or sweeper settles admission without overriding a veto. Row removal, turn-mode Idle transitions, fresh watcher idle and released watcher exit recheck the cancelled foreground owner and host evidence in `zombie_foreground_release::release_with_evidence`. A stop resumes its queue directly after row removal. An idle event publishes `QueueEligible` for a legacy queue or wakes its installed owner. Busy panes do not arm finalizer polling. |
| Terminal | A mailbox release alone is not an eligible projection. The completion listener still waits for QueueEligible; an already proved cancelled release issues a direct scheduling event. |

Weak fairness assumes that the required evidence eventually arrives, a dropped listener eventually reconnects and a granted task runs. Permanent failures, exhausted retry budgets, a replacement owner and lost durable storage are not progress claims. The model treats the scheduler slot as a coalescing boundary; it tests neither wall-clock time nor the number of low-level notifications.

| Configuration | Backstop | Expected | Observed (TLC 1.7.4, two runs each) |
|---|---|---|---|
| QueueHoldReleaseBefore.cfg | none | EventuallyStarted violation | RED: EventuallyStarted |
| QueueHoldReleaseAfter.cfg | none | Fenced, UniqueKick, Preserved, EventuallyStarted | GREEN |

Only these two configurations were selected. The expected-result check returned `STEP_RC=0`. The existing slow worker and supervisor remain for other sources until S1b.
