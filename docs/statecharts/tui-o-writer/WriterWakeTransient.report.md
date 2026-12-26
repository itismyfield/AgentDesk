# Discord intake custody across a transient outage

Refs #8620. Baseline `59a4a5d6576a8517e72f0fbd1bd96a1a42d719f2`.

[WriterWakeTransient.cfg](WriterWakeTransient.cfg) covers startup before writer registration and an execution-owner PG timeout before any verified permit. The deadline can win before delivery, or delivery can suppress the notice. A terminal store failure after custody emits one refusal and releases the original without execution. The model has one Discord source and one outage. It assumes Discord eventually acknowledges notice operations. The queue and Discord nonce are the implementation's custody and notice identities.

TLC passed all invariants and temporal properties over 734 distinct states, including `TransientNoStaleNotice`.

```mermaid
stateDiagram-v2
    [*] --> Held: Transient input
    Held --> Stored: Queue commit
    Stored --> Stored: Redelivery, checkpoint, or one notice at deadline
    Stored --> Ready: Readiness edge or post-commit recheck
    Ready --> Ready: One notice at deadline if the source is still held
    Ready --> Executed: Current placement and queue claim
    Stored --> Refused: Terminal store failure and acknowledged notice
    Executed --> NoticeCleared: Delete the posted notice when custody ends
    Refused --> NoticeCleared: Delete the posted notice when custody ends
```

| Model transition | Code |
| --- | --- |
| `TransientInput` | `src/services/discord/router/intake_dispatch/admission.rs:119`, `:156`, `:172` and `src/services/cluster/intake_router_hook/o_input.rs:14` |
| `TransientStored` | `retain_transient` in `src/services/discord/router/intake_dispatch/boot_custody.rs` and `hold_in_custody` in `src/services/discord/router/intake_dispatch.rs` |
| `TransientCheckpoint` | The durable custody result in `src/services/discord/router/intake_dispatch.rs` |
| `TransientLease` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:888` and `src/services/discord/router/intake_dispatch/boot_custody.rs:55` |
| `TransientExecutionRead` | `src/services/discord/runtime_bootstrap/owner_cleanup.rs:103` invokes `src/services/discord/runtime_bootstrap/owner_execution.rs:202` to resume a verified permit, then restarts the appropriate writer. |
| `TransientWriter` | `src/services/discord/runtime_bootstrap/o_writer_host.rs:422` |
| `TransientLevel` | `src/services/discord/router/intake_dispatch/boot_custody.rs:94`, `:148` |
| `TransientRedelivery` | `src/services/discord/router/intake_gate.rs:261` and `src/services/discord/queue_io/input_owner/ingress.rs:463` |
| `TransientDeadline`, `TransientNotice` | `src/services/discord/router/intake_dispatch/boot_custody.rs::retry` and `deliver_notice` consult `discord/mailbox_ops.rs::mailbox_custody_pending` before posting. A committed native membership receipt for the exact attempt and full original group ends displayed custody even while its input is still stored in the V2 head or native retention. |
| `TransientClearNotice` | `clear_notice` in `src/services/discord/router/intake_dispatch/boot_custody.rs` rechecks that same displayed custody predicate, including when resuming a journal. It uses the journaled message ID or the marked reservation and retries deletion until Discord acknowledges it. An unmarked legacy reservation has no identifiable message to delete. |

Recovered V2 queues resume notice cleanup for the busy head and each claimed follower, and for the original released after an acknowledged permanent writer refusal. Discord's missing-channel and forbidden responses end cleanup with a durable `DeleteUnavailable` outcome. A notice may remain visible when Discord denies deletion. The TLC model assumes access to the notice.
| `TransientStartupFailed` | `host_channel` in `src/services/tui_o/writer/host.rs` records the failure, then `retry` in `src/services/discord/router/intake_dispatch/boot_custody.rs` logs it and wakes the held input. |
| `TransientRefuse` | `src/services/discord/router/intake_dispatch/queued.rs:145` (V1), `:365` (V2), and `src/services/discord/router/intake_dispatch/notice.rs:116` for the acknowledged refusal. |
| `TransientClaim` | `src/services/discord/router/intake_dispatch/queued.rs:93`, `:409` and `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:204` |

| Intake observation | Transient evidence | Custody and retry |
| --- | --- | --- |
| Routed-source and replay preflight, `src/services/discord/router/intake_dispatch/admission.rs:119` | Typed SQLx connection, pool acquire timeout, PostgreSQL statement timeout (`57014`), lock timeout (`55P03`) or shutdown error | Live V1/V2 enqueue. A V1 drain restores the claimed head and a V2 drain retains the admission ticket. |
| O writer readiness, `src/services/discord/router/intake_dispatch/admission.rs:172` | Gateway lease `Unknown`, temporary execution-owner reads including initial PG timeout, or a selected local O writer before registration or readiness | Same queue custody, then re-read readiness. Lease and writer wakeups use the existing queue claims. |
| Cluster placement recheck, `src/services/cluster/intake_router_hook/o_input.rs:14` | Same O readiness evidence at the second observation, or a typed connection failure in fallback or execution-policy reads | The routing outcome carries the reason into the same queue custody. The next drain reruns placement. |

## Deployment observation

After the next PG interruption or deployment restart, record its start time and examine the current and rotated Discord server logs for the following 24 hours.

```bash
rg -z -H 'keepalive failed|re-acquired singleton lease|intake_hold|intake_notice_posted' \
  "$HOME"/.adk/release/logs/dcserver.stdout.log*
```

Filter to the observation window using the log timestamps. For each affected provider, correlate `intake_hold` with `intake_hold recovered` or `intake_hold failed` by `provider`, `channel_id` and `input_id`. Count successful `intake_notice_posted` events with `reason_class=transient` and `notice_kind=blocked`. The acceptance count is **0**. For each confirmed outage, also match every blocked post in the affected provider and channel to its `input_id` and the surrounding owner-read or lease errors. Count a post caused by the outage even if its log class says `permanent`. For each source held through the deadline, check the number of distinct custody `notice_id` values and confirm that recovery leaves the source eligible for the existing queue claim. Record the incident time, observation window and counts with the deployment result.
