# Turn presence: Full, Tail, and Unbound

Turn activity is an observation used by the existing input and automatic queue
gates. An Idle observation does not bypass routing, host readiness, mailbox
ownership, pending/lease persistence, input fences, or queue eligibility. It never deletes a transcript, clears an execution row, or
replaces a session.

## Tail switch and size boundary

`ADK_TURN_PRESENCE_TAIL` is read once per process. Tail defaults to enabled.
Use `0`, `false`, `no` or `off` to disable it. The shared boolean parser trims
whitespace and ignores case. Invalid values warn and use the default.
Restart the process after changing the value.

A cold transcript at or below 256 MiB uses Full. A cold transcript above that
boundary uses a 32 MiB observation window when Tail is enabled. Tail disabled
leaves that cold source Unknown. A Full reader already installed continues
reading when its file grows past 256 MiB.

Tail discards an initially cut record through its LF and preserves the final
partial record. Its bootstrap snapshot is not the current EOF. Effect-point
polls read at most 4 MiB of new bytes, so a growing transcript may stay
`catching_up` across several reads. A typed resume carries its mode, evidence,
and remaining bootstrap budget and validates the old observation before
handing its evidence to the new reader.

Codex Tail needs an observed opener and its matching closer. A closer alone,
a foreign closer, an anonymous boundary, or a replaced source cannot reuse an
older opener. Claude retains the existing strict end-envelope rule. Neither
provider uses a ready pane to turn an unproven Tail into Idle.

## Unbound and expected Unknown results

A missing watcher alone does not prove that a channel is idle. For hc and rex,
[hosted_bound.rs](../src/services/chat/watch/activity/unbound/hosted_bound.rs)
checks the current reattachment route and the recorded hosted execution.
A thread can have a different route from its parent. Keep its channel identity
when checking the binding and ownership evidence.

When no watcher is bound, `collect` in
[live_read.rs](../src/services/chat/watch/activity/unbound/live_read.rs)
compares two snapshots. A stable `Absent` verdict produces Idle with
`no_session`. This can cover a missing or retired execution when there is no
conflicting ownership evidence. A changed snapshot invalidates the observation.

Keep the input queued while the observation is Unknown.

- `catching_up`: the reader has not reached the current EOF.
- `facts_resumed`: a typed handoff is awaiting sufficient new evidence.
- `no_turn_boundary`: Tail cannot prove the current turn closed.
- `facts_halted`: replacement, shrink, corruption, or failed continuity.
- `watcher_unbound`: related execution evidence still exists.
- `session_identity_unresolved`: candidates, ownership, or host inputs disagree.
- `session_probe_failed`: absence could not be observed reliably.
- `superseded` means a newer observation or changed input invalidated this reading.

## Verification before deployment

Check both hc and rex in an isolated channel and a thread. Record the selected
host, binding, result and input count without copying transcript or pane content.
For a missing or retired execution, confirm that only the selected host gets
the new input after admission. With conflicting ownership, verify that the
queued head remains in place and no host gets input.

The [hosted activity tests](../src/services/chat/watch/activity/unbound/hosted_bound_tests.rs)
cover restart with a missing or retired execution
(`restarted_hosted_channel_drains_only_an_admitted_bound_run_without_a_watcher_pg`)
and a legacy row that may still be running
(`restarted_hosted_legacy_row_holds_only_while_it_may_run_pg`).
Record a skipped database case separately from a live host observation.

## Queue progress and rollback

After both Mac checks, the coordinator verifies AC7 on an eligible large Idle
channel: the former size hold clears, the exact eligible head progresses, and
new human input reaches its selected execution boundary. Also check capped
eligibility, pending/lease state, active tokens, external rows, routing/recovery
and host holds, and already answered entries. Success does not mean all Unknown
results disappear or that duplicate queue entries are removed.

To disable cold Tail, the coordinator sets `ADK_TURN_PRESENCE_TAIL=0` in the
existing startup environment and restarts the process. Unbound protection,
verified first-start behavior, host separation, stale-reading rejection, and
installed Full readers remain active. Tail off is not a rollback of all S1.
Deployment with Tail off still requires the T11/T16 checks. If the activation
itself is at fault, the coordinator assesses reverting S1 as a unit.
