# Stopping a turn or ending a session

## Lifecycle actions

- `soft clear`: clear visible conversation state and provider session reuse. User action such as `/clear`.
- `hard reset`: reset provider/model state.
- `force-kill`: immediately terminate unhealthy runtime state. Use this for deadlock, auth failure, prompt-too-long, and comparable hard-stop reasons.
- `auto cleanup`: system-driven cleanup for stale or expired sessions. This is distinct from `force-kill` even if it shares the same low-level stop path.

## Cancellation, idle cleanup and alerts

- `/stop`, `!stop`, `/skill stop`, and turn-cancel APIs cancel the active turn.
- Idle cleanup closes a session after `session_idle.close_minutes` (30 by default, including structured connections) without checking the terminal composer, so text typed there but not sent can be lost. The conversation is kept.
- Repeated lifecycle alerts are deduped in `message_outbox` by `(target, reason_code, session_key)` within a short TTL.

## Disconnecting an external session

`agentdesk unbind`, the [unbind API](../../src/server/routes/session_termination.rs) and a Discord thread deletion
request the same release. Changing conversations in the original window also requests release. Closing
that window alone lets AgentDesk resume the conversation in the thread.

The request survives a restart. AgentDesk waits for the current answer and any pending posts to settle,
then clears the execution record and session IDs, releases input ownership and queues the notice in one
transaction. The old thread stops accepting input. You can [bind the same conversation](../design/i11414-bind-session.design.md)
to a new thread.

At startup, AgentDesk checks older threads that predate the release marker. It records the release once
when the local execution is retired, the session is disconnected and the matching owner has released it.
Unreadable records, conflicting owners and executions belonging to another computer stay on hold.

## Shell cleanup

- **agy shell cleanup** runs on explicit session close. Turn completion, cancellation and idle retirement leave detached shells alone. On Linux the orphaned shell must carry the channel directory in its environment. On macOS the relay records shell sessions it observes starting under the provider’s process group. Cleanup checks the session leader’s executable and start time against that record. Unobserved shells remain running.

[Discord session lifecycle](../discord-session-lifecycle.md)
