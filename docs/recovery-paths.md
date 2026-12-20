# Recovery Paths Contract
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/mod.rs src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/runtime.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_paths/restart.rs src/services/discord/recovery_paths/shared.rs -->

Source-of-truth for the three recovery paths that resurrect an inflight turn
after tmux, watcher, or dcserver disruption. Tracks issue **#1074** (905-5)
and absorbs issue #917.

`src/services/discord/recovery_engine.rs` is now a facade for the recovery
paths. The restart scan body lives in
`src/services/discord/recovery_engine/restore_inflight.rs`; runtime and manual
rebind bodies live in `recovery_engine/runtime.rs` and
`recovery_engine/manual_rebind/mod.rs`. This document is the contract for those
paths and their shared helpers.

## Path Inventory

| Path             | Entry point (fn)                                    | Trigger                                                   | Sync / Async |
|------------------|-----------------------------------------------------|-----------------------------------------------------------|--------------|
| restart          | `recovery_engine::restore_inflight_turns`           | dcserver startup, after DB/runtime init                   | async        |
| runtime          | `recovery_engine::reregister_active_turn_from_inflight` | mid-execution: mailbox rediscovers inflight file it does not own | async |
| manual_rebind    | `recovery_engine::rebind_inflight_for_channel`      | operator POST `/api/inflight/rebind` or `/rebind` slash    | async        |

Current split layout:

- `recovery_engine/restore_inflight.rs` — restart scan, watcher reattach, and
  session-died retry handoff.
- `recovery_engine/runtime.rs` — runtime rediscovery / active turn re-register.
- `recovery_engine/manual_rebind/` — operator-driven rebind/adoption path.
- `recovery_paths/restart.rs` and `recovery_paths/shared.rs` — restart-path
  subroutines and shared relay-outcome helpers already consumed by the facade.

## Entry Conditions

### restart
- `dcserver` has just booted and the runtime root has been resolved.
- DB is reachable; `ChannelMailboxRegistry::global()` is initialised.
- For each persisted inflight file under `$RUNTIME_ROOT/runtime/discord_inflight/<provider>/*.json`:
  - Provider binary is resolvable via `binary_resolver`.
  - Recovery reads restart proofs before `restart_report::flush_restart_reports`
    logs and retires terminal reports without posting a channel message.
- Successful reconnection, completed delivery, and a confirmed end with no
  response text do not produce recovery banners. Existing output owners still
  deliver answers and retain their receipts and deduplication. A response that
  could not be delivered keeps the existing guarded failure notice and asks the
  user to resend only if they did not receive an answer.

### runtime
- A turn is already running (watcher registry has a slot), **and**
- An inflight file is discovered that does not match the current watcher
  generation (hot-swap, rebind-in-progress, late restart cleanup).
- The caller holds the mailbox handle for the target channel.

### manual_rebind
- HTTP 200 after auth/authorization check.
- JSON body contains a valid `channel_id` + target `tmux_session_name`.
- The channel mailbox exists and is not in `Shutdown` state.

## Side Effects (per path)

| Effect                         | restart | runtime | manual_rebind |
|--------------------------------|---------|---------|---------------|
| Deletes inflight file          | yes (on recovery terminal) | yes (on replace) | yes (on rebind success) |
| Kills tmux session             | no      | no      | no            |
| Writes handoff file            | yes (interrupted path)     | yes (interrupted path)   | no            |
| Inserts DB turn row            | yes (completion or handoff)| yes (completion)         | no            |
| Emits `recovery_fired` metric  | yes     | yes     | yes           |
| Mutates channel mailbox state  | yes     | yes     | yes           |
| Spawns new watcher             | yes     | yes     | yes           |

## Watcher Ownership

Normal watcher registration has one policy for all recovery paths: a tmux
session has at most one live watcher. Duplicate attach attempts for the same
`tmux_session_name` reuse the existing live handle and return that handle's
owning Discord channel; callers must pause, resume, or mark delivery on the
owner slot, not necessarily the requested channel. A same-session handle is
replaced only when the existing handle is already cancelled, which is the
registry's provable stale marker. A different tmux session on the same Discord
channel may still replace the channel slot so new-turn recovery is not blocked
by an older session.

The missing-inflight reattach fallback repairs metadata without breaking tmux
ownership. When a live watcher already owns the same tmux session, the fallback
persists a synthetic rebind-origin inflight record and reuses that owner slot;
it does not cancel the incumbent watcher or spawn a fresh generation. A new
watcher is spawned only when no live watcher owns the tmux session.

## Watcher Lifecycle And Route Ownership

Watcher lifetime follows the tmux session, not the Discord route that most
recently noticed it. The route that wins the watcher claim becomes the owner
channel for that `tmux_session_name`; later start/attach, restart recovery, or
manual rebind calls for the same live tmux session must reuse that owner slot.
Those callers must apply turn rotation state (`paused`, `pause_epoch`,
`resume_offset`, and `turn_delivered`) to the returned owner channel. Applying
the state to the requested channel can strand the live relayer and recreate
duplicate relay races.

Normal watcher shutdown is tmux-liveness driven. A terminal-success event does
not detach the watcher while the tmux pane remains alive; the watcher stops
only after tmux death is observed, then removes its slot quietly. Operator
stop/cancel paths that report `killed=false` preserve watcher ownership and do
not raise the watcher's cancel flag. They also preserve persistent inflight
state for live-session handoff, so the live tmux session remains the watcher's
lifecycle authority. Force-kill and hard-stop paths are different: they remove
the watcher slot, clear inflight state, and raise the watcher's cancel flag so
the loop exits without issuing session-ended relay noise.

Manual rebind is route adoption, not relay multiplication. If a live watcher
already owns the target tmux session, `rebind_inflight_for_channel` returns a
non-spawning reuse result and leaves delivery with the incumbent watcher.

## Common Finalizer Shape

All three paths funnel into the mailbox "finish turn" sequence. The common
contract for the finalizer:

1. Transition mailbox state to `FinishingTurn` (exclusive).
2. Persist final DB row (`turns`) with recovered response + token usage.
3. Delete the channel's inflight file via the per-channel `clear_inflight_state`.
4. Clear watchdog deadline override.
5. Emit `turn_completed` / `recovery_fired` observability events.
6. Decrement global active counter; check deferred restart.

Normal completion, explicit cancel, recovery, and watchdog-timeout all flow
through the same `finish_recovered_turn_mailbox` / `stop_turn_*` helper
chain. This is the invariant #1074 protects.

## Session Identity

All three paths parse the same session-key shapes. Parsing is centralised in
`src/services/discord/session_identity.rs` (introduced under #1074). Forms:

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

## Inflight Cleanup SSoT

**Canonical owner**: `src/services/discord/inflight.rs`. Inflight JSON files are
deleted by channel key (`clear_inflight_state` and its identity-checked variants),
never by a tmux-name directory scan: another runtime's row may carry the same name.

## Discord Adapter Boundary

Discord adapter layer (`router/`, `gateway.rs`, `discord_io.rs`) MUST NOT
mutate lifecycle state (mailbox state, inflight files, watcher registry
slots) directly. Those mutations belong to:

- the orchestrator/health layer, and
- the recovery paths (restart / runtime / manual_rebind).

Adapter callers invoke those layers via public `pub(super)` / `pub(crate)`
entry points. This boundary is tested indirectly by the high-risk recovery
lane (`docs/high-risk-recovery-lane.md`).

## Deferred Work

Tracked under #1074 / #3834 follow-ups:

- Continue splitting `recovery_engine/restore_inflight.rs` internally; it still
  contains the large restart scan and session-retry flow.
- Keep `recovery_engine.rs` as a thin facade until all external callers can move
  to narrower recovery-path modules without alias churn.
