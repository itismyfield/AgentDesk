# Recovery Paths Contract

What this process restores after dcserver restarts, after its session host
answers late, or after a gateway handover. It is the vocabulary for reading the
boot log and for deciding where a new recovery step belongs.

Until #7651 the relay kept one `discord_inflight` row file per channel and had two
recovery paths that rebuilt a turn from it (issue #1074). That relay is gone: no
step below reads or writes such a file, and there is no watcher registry to
re-attach. The
[last version that describes those paths](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/docs/recovery-paths.md)
is history, not a runbook.

## What survives a restart

| State | Kept in | Restored by |
|---|---|---|
| Which host and pane run a channel's session | the session's `hosted_execution` record in PostgreSQL | `src/services/chat/recovery/session_reader.rs` |
| Queued input, and input already handed to a provider | the input owner's file and the native settlement of its channel (`src/services/turn_orchestrator/queued_head/`, `src/services/turn_orchestrator/native_settlement/`) | `src/services/chat/input/boot_native.rs`, `src/services/chat/recovery/boot/queued.rs` |
| What was posted for each piece of an answer | the writer's ledger under `o_store` (`src/services/tui_o/store/`) | the writer itself, see I24 in [`relay-state-contract.md`](relay-state-contract.md) |
| What an agy recorded turn still owes | its journal and spool | `src/services/discord/answer_port/agy/recovery.rs` |
| What was answered | the PostgreSQL turn receipts | read by the steps below, see I26 and I27 |

A turn itself is not rebuilt. Its session keeps running in the host, the writer
continues the answer from the transcript, and the settlement of its input ends the
turn.

## Boot order of one provider runtime

`run_bot` in `src/services/discord/connect.rs`:

1. `owner_execution::prepare` restores execution authority before any local writer
   can resume.
2. `boot_native::prepare_native_boot` loads the stored input owners of Claude,
   Codex and agy. State it cannot confirm yet is held: the step repeats before
   intake opens, and health shows `native_boot_restore_held`. State it must refuse
   stops this runtime with `native_boot_refused`. When it is ready, Claude and Codex
   run one pass over this node's session-host rows (`session_reader::reconnect_restarted_sessions_forced`).
3. The channels that use the TUI relay are confirmed, and the relay starts. It
   repeats the session-host pass every five seconds, so a host that answers late is found
   without a restart.
4. The rest depends on the role:
   - **Runner without a gateway:** starts the writers, restores the stored queues,
     then takes intake. It never replays Discord history.
   - **Standby:** the same without a gateway lease; it keeps asking for the lease.
     Promotion is a restart of the process.
   - **Gateway:** takes the lease, starts the writers, then runs the task below.

## Gateway recovery task

`src/services/discord/connect/recovery_flush.rs`, in this order:

1. `adopt_restarted_turns` adopts recorded executions still present after restart; on Unix, `drain_agy_at_boot` follows.
2. For agent bots, `boot_catch_up` restores the stored queues, then reads the Discord history of each
   channel for messages that arrived while no process was listening
   (`src/services/discord/catch_up.rs`). Only a gateway whose tenure is settled may
   read history. A channel or active thread is not read when the gateway's
   `last_message_id` equals the id its last scan reached; a missing or different id,
   or an owed retry, is read. `boot catch-up channel scans` logs both counts.
3. `kickoff_idle_queues` starts channels that have queued input and no turn.
4. `complete_active_reconcile` opens intake. Utility bots skip steps 2–4 and mark reconciliation complete directly.
5. `recover_pending` delivers what recorded turns still owe.
6. `kickoff_idle_queues` runs again for messages queued during reconciliation.
7. Restart reports are retired in a loop. Terminal reports are logged, not posted.

## What the steps may do

- The session-host reconnect pass reads execution records and host state; it never types into a pane. It can retire an execution
  whose host was replaced, close the pane of a launch that was never recorded, and
  then let that channel's queue start.
- The queue steps start turns only through the input owner of the channel, so an
  input that is already accounted for is not started again (I27).
- An input whose run cannot be decided is kept as unconfirmed and reported. It is not
  started again by recovery.
- An answer is continued by the writer from its ledger and the transcript. No other
  step posts answer text.

## Session Identity

Every path parses the same session-key shapes. Parsing is centralised in
`src/services/chat/session/identity.rs` (introduced under #1074). Forms:

- legacy: `<host>:<tmux_name>`
- namespaced: `<provider>/<token_hash>/<host>:<tmux_name>`

Production session-key call sites that need host/tmux identity route through
`SessionIdentity::parse` or its `tmux_name_from_session_key` wrapper. Remaining
raw colon splitting uses are non-session string parsing, the parser
implementation itself, or explicitly out-of-scope compatibility surfaces.

The namespaced key is a **locator**, not the durable Discord channel identity.
GO-A1 (#4913) adds an optional semantic identity tuple on PostgreSQL session
rows: `(provider, discord_token_hash, channel_id, identity_kind)`. Ordinary
channels and threads use their exact Discord snowflake (a thread never reuses
its parent id); `scheduled_snapshot` is explicit and excluded from the unique
`discord_channel` authority. Raw bot tokens are never persisted.

`session_key_aliases` maps prior locators to the durable `sessions.id` row.
Resolution is ordered exact primary locator, exact alias, then unique canonical
identity when that tuple is supplied. Provider-selector reads, `/resume` context,
idle cleanup, force-kill ownership lookup, and heartbeat guards resolve an old
locator to that same primary row before reading or mutating it. `/resume` pins the
resolved durable `sessions.id` across its guard-to-update seam, so a concurrent
alias remap cannot redirect the update to another row.

If two evidence sources point to different rows, or multiple legacy rows claim a
tuple, write/destructive paths return a typed conflict instead of selecting,
merging, deleting, renaming, or killing a session. The primary and alias tables
also share one trigger-maintained `session_locator_namespace` claim, making a
concurrent legacy primary insert versus alias insert serialize to exactly one
owner. New hooks dual-write identity fields; omitted fields permit safe same-owner
legacy convergence but never provider/channel reassignment or last-writer-wins.
Conflicts emit only a closed category, normalized provider, and numeric channel
identifier; neither raw Discord tokens nor full token namespaces/locators enter
the diagnostic.

## Discord Adapter Boundary

The Discord adapter layer (`router/`, `gateway.rs`, `discord_io.rs`) MUST NOT
change lifecycle state directly. A channel's mailbox, its input owner and its
settlement change only through their actor. Adapters call the `pub(super)` or
`pub(crate)` entry points of those layers.

The high-risk recovery lane tests this boundary indirectly
(`docs/high-risk-recovery-lane.md`).
