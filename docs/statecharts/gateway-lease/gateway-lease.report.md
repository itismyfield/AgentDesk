# Gateway lease — preferred-node handback (#8351)

Code SHA: `b012692aa3a98bdc4ed4c0543a81013a5a332ff6` (Before), plus the #8351 round-2 retry (After).
Model: [GatewayLease.tla](GatewayLease.tla). One provider (Claude), two nodes: P is the preferred node and tui_o home; N is non-preferred and tui_o Foreign.

## Rules

- `LeaseReturnsToPreferred` (PROPERTY): `<>[](lease = "P")`. Restarts are bounded (`MaxRestarts = 2` each), so once they stop and P is online, the lease ends up on P and stays there.
- `ForeignQueueDrains` (PROPERTY): `[](queued => <>~queued)`. An unread O-channel source held on N (Foreign) eventually reaches the home.
- `LeaseMatchesRuntime` (INVARIANT): the lease holder is exactly the node whose runtime is serving.

`PAcquire` (preferred-poll) is strong-fair. Between N's unlock and N's own retry the lock is free only intermittently. In code, P polls every 5 s and N's yield grace is 90 s.

## Results (TLC 1.7.4, plain `java`, WSL)

`blocker` separates the observed cause from the one this fix leaves alone. A held restore (`busy`, logged on 11-23 as `native control history busy`) clears when the history lock holder finishes. A refusal (`refused`: preparation or boot reaper) does not clear inside the process. `Refusable = FALSE` limits P's restarts to busy holds.

| cfg | Mode / Refusable | result |
|---|---|---|
| GatewayLeaseBefore | `abandon` / FALSE — `runtime_bootstrap.rs:299-301` at b012692 | RED: `LeaseReturnsToPreferred`, `ForeignQueueDrains` |
| GatewayLeaseAfter | `retry` / FALSE — round 2: a held restore is retried every 5 s | GREEN |
| GatewayLeaseAfterRefused | `retry` / TRUE — a refusal still ends the runtime | RED (known gap, left by decision; health now shows `native_boot_refused`) |
| GatewayLeaseNoYield | `noyield` / FALSE — mutation without the keepalive yield | RED: same two rules |

No chart is generated: the `statechart` skill is not installed on the WSL lane.

## A preferred holder during backup startup (#8520)

The preferred process advertises its provider while waiting and while serving. At startup
and on each yield poll, the backup checks who holds this gateway's lock. A matching
preferred holder takes the normal lock-attempt path to standby. A genuine waiter gets
the grace period. `graceExpired` represents the timeout warning before the fallback attempt.

`GatewayLeaseAfter.cfg` checks `PreferredHolderSettles` on both decisions along with
`LeaseMatchesRuntime` and the existing liveness properties. TLC explored 386 distinct
states (1,351 generated) without an error. Removing the holder check at startup produced
`booting → yielding` with P holding. Removing it at the next poll produced
`yielding → graceExpired` after P acquired. Both mutations violated `PreferredHolderSettles`.

## Before counterexample (matches the 11-23 incident)

1. P restarts (`PRestart`). The restart leaves a native record whose boot restore refuses (`blocker = TRUE`).
2. P boots. Restore is held (`busy`), `prepare_native_boot` returns false and run_bot returns (`PRefuse` → `pRt = "dead"`). No `GATEWAY-LEASE` line, and no `waiting_providers` advertisement.
3. The cause clears (`ClearBlocker`). P never retries.
4. N restarts and boots. `yield_to_preferred_gateway` sees no waiter and acquires at once, which matches the mac-mini re-acquire at 14:54. The keepalive yield needs `node_awaits_gateway(P)`, so N holds the lease forever. The O input stays queued.

## Replay against code

| Model step | Code |
|---|---|
| PRefuse (Before) | `src/services/discord/runtime_bootstrap.rs:299-301` → `runtime_bootstrap/native_input.rs:16-35` (three `return false` arms; `native_prepare::enabled()` is always `true`, `turn_finalizer/native_prepare.rs:15`) |
| busy held, retried (After) | `runtime_bootstrap/native_input.rs` `await_native_boot` (`NativeBoot::RestoreHeld` loop, 5 s) |
| PPrepare → PWaiting | `runtime_bootstrap.rs:353` → `gateway_lease.rs:488-499` → `acquire_as_preferred_gateway` `gateway_lease.rs:229-319`; waiter publish at `:243-261` |
| PAcquire | `gateway_lease.rs:265-293` (5 s loop, `GATEWAY_PREFERENCE_POLL_INTERVAL`) |
| NStart / NYieldEnd | `gateway_lease.rs:500-529`, `yield_to_preferred_gateway` `:154-225` |
| NStandbyTake | `gateway_lease_recovery.rs` `spawn_standby_gateway_retry` |
| NKeepaliveYield | `gateway_lease.rs:787-822` (the `preferred_gateway_is_waiting` `:118` → `should_yield_to_preferred` `:98` → `node_awaits_gateway` `cluster/intake_worker_capabilities.rs:131`) |

Not modeled: the handback breaker (`gateway_handback_breaker.rs`). It suppresses the keepalive yield after dense empty handbacks; on 11-23 no handback happened, so the breaker was not involved.
The preferred node's restart-pending standby (`gateway_lease.rs:304-311`) is not modeled either. That standby retries without advertising a waiter.

## SIGTERM during a preferred lease wait (#8386)

In `GatewayBootShutdownMultiStuckLease.cfg`, another provider handles SIGTERM
while Claude waits for a gateway held elsewhere. The holder need not yield, so
`BarrierEnds` fails in the original configuration. With
`GatewayBootShutdownMultiStuckLeaseAfter.cfg`, the preferred waiter sees the
process mark and gives up its slot. TLC passes both `BarrierEnds` and
`MarkedLeaseStops`. The model's lease-failure configuration still exercises
the separate failed-acquisition path.

The Rust subprocess test keeps the PostgreSQL holder in the parent. The child
observes the held attempt, receives one OS SIGTERM, verifies that Claude's
local waiter is withdrawn and that it consumed one slot, then exits when the
last provider handles the same mark.

## Foreign O intake (#8487)

The model follows one original received on N while it holds the gateway. Discord
history retains the source until P returns as the gateway and authorized writer.
`NoForeignRefusal` requires zero refusals. `UnreadSourcePreserved` requires the
pending original to stay ahead of the checkpoint. `ForeignAtMostOnce` and
`ForeignQueueDrains` require one durable recovery of that original.

TLC 1.7.4 matched all four retained configurations. `GatewayLeaseAfter.cfg`
passed all four input rules and the lease rules, including the preferred-holder
startup check. The three historical configurations retained their expected
`ForeignQueueDrains` and `LeaseReturnsToPreferred` counterexamples.

The model treats the configured home as the authorized writer at handback. The
Rust integration test separately exercises an actual remote PG owner observation
and the owner's later recovery. Recovery uses the existing Discord history age
and pagination policy. Dynamic child discovery uses the visible active threads
of a verified O parent. Host polymorphism is inapplicable to this Discord
intake and posting boundary.

### Model transitions and code

| Transition | Code coordinate |
|---|---|
| `Init` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:281` acquires the preferred lease. The keepalive installs the owned epoch at `src/services/discord/runtime_bootstrap/gateway_lease.rs:765`. |
| `PRestart`, `NRestart` | `src/services/discord/runtime_bootstrap/shutdown.rs:21` receives the shutdown signal. |
| `PBoot`, `NBoot` | `src/services/discord/runtime_bootstrap.rs:168` enters `run_bot`. |
| `PPrepare` | `src/services/discord/runtime_bootstrap/native_input.rs:109` accepts native readiness. `src/services/discord/runtime_bootstrap/gateway_lease.rs:234` enters the preferred waiter path. |
| `PRefuse` | `src/services/discord/runtime_bootstrap/native_input.rs:120` returns after an explicit native refusal. |
| `ClearBlocker` | `src/services/discord/runtime_bootstrap/native_input.rs:125` retries the held restore and observes readiness at `src/services/discord/runtime_bootstrap/native_input.rs:109`. |
| `PAcquire` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:281` checks and takes the lock while polling. |
| `NTryLock`, `NStart` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:471` starts lease selection and uses the lock attempt at `src/services/discord/runtime_bootstrap/gateway_lease.rs:379`. |
| `NYieldEnd`, `NAfterGrace` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:183` checks the holder and grace during the yield loop and `src/services/discord/runtime_bootstrap/gateway_lease.rs:522` attempts acquisition after that path. |
| `NStandbyTake` | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:634` starts the standby acquisition loop. |
| `NKeepaliveYield` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:804` decides to hand back and `src/services/discord/runtime_bootstrap/gateway_lease.rs:822` releases. |
| `Arrive` | `src/services/discord/router/intake_gate.rs:585` checks for a remote writer before attachments and busy queue effects. `src/services/discord/router/intake_dispatch/writer_hold.rs:4` checks direct admission and its asynchronous placement recheck is at `src/services/discord/router/intake_dispatch/writer_hold.rs:18`. |
| `Deliver` | `src/services/discord/catch_up.rs:552` runs both sweeps. `src/services/discord/catch_up/phase1_sweep.rs:703` and `src/services/discord/catch_up/phase2_sweep.rs:468` enqueue under the current owner observation and claim token. |

### Entry points that affect the modeled intake

All Discord entry points for these transitions share the placement or recovery
paths below.

| Entry point | State effect |
|---|---|
| Gateway boot, standby, handback and shutdown | `src/services/discord/runtime_bootstrap.rs:366` selects the boot lease path. `src/services/discord/runtime_bootstrap.rs:467` starts standby retry. `src/services/discord/runtime_bootstrap/gateway_lease.rs:730` requests release via the keepalive. `src/services/discord/runtime_bootstrap/gateway_lease.rs:752` owns the keepalive loop and `src/services/discord/runtime_bootstrap/shutdown.rs:5` owns signal shutdown. |
| PG execution observation at boot and refresh | `src/services/discord/runtime_bootstrap.rs:274` prepares the observation. `src/services/discord/runtime_bootstrap/owner_cleanup.rs:98` refreshes it. `src/services/discord/runtime_bootstrap/owner_execution.rs:115` installs it at boot, `src/services/discord/runtime_bootstrap/owner_execution.rs:197` suspends on a remote observation and `src/services/discord/runtime_bootstrap/owner_execution.rs:202` and `src/services/discord/runtime_bootstrap/owner_execution.rs:238` resume or install the local view. |
| Gateway live text and busy-inject | `src/services/discord/router/intake_gate/gate.rs:38` stops the remote input at the gateway. The early check also protects the busy branch at `src/services/discord/router/intake_gate.rs:993`. |
| Gateway attachments and direct text dispatch | `src/services/discord/router/intake_gate.rs:639` handles attachment admission. `src/services/discord/router/intake_dispatch.rs:594` and `src/services/discord/router/intake_dispatch.rs:626` admit before moving the O checkpoint. `src/services/discord/router/intake_dispatch.rs:647` handles nonlocal attachments. `src/services/discord/router/intake_dispatch.rs:692` preserves the checkpoint on a writer block and `src/services/discord/router/intake_dispatch/notice.rs:33` returns silently for a remote O writer. |
| Boot history catch-up | `src/services/discord/runtime_bootstrap/recovery_flush.rs:43` runs the boot sweep through `src/services/discord/catch_up/tenure_gate.rs:14`. Provisional tenure schedules a retry at `src/services/discord/catch_up/tenure_gate.rs:30`. |
| Periodic catch-up | `src/services/discord/runtime_bootstrap/framework_setup.rs:117` starts the periodic job, which calls catch-up at `src/services/discord/runtime_bootstrap/spawns.rs:578`. |
| Queue-drain catch-up | `src/services/discord/runtime_bootstrap/shared_data.rs:5` wires the retry entry at `src/services/discord/catch_up.rs:416`. |
| Both sweep phases | `src/services/discord/catch_up/o_threads.rs:20` discovers active O children. `src/services/discord/catch_up/o_threads.rs:70` skips remote candidates without moving their recovery cursor. `src/services/discord/catch_up/o_threads.rs:119` prepares any original attachments and rechecks the owner at enqueue. The phases advance the durable frontier at `src/services/discord/catch_up/phase1_sweep.rs:242` and `src/services/discord/catch_up/phase2_sweep.rs:213`. |

### Rust contracts

- Category ②, retained. `foreign_o_input_waits_for_home` verifies zero
  Discord posts and zero checkpoint or queue changes for both configured-home
  Foreign and remote PG ownership. It also covers the ordinary writer refusal.
- Category ②, replacement. `foreign_o_input_recovers_once_after_handback_pg`
  exercises an actual PG owner observation, receives the source on the other
  node, and recovers that same ID through Discord history on the home. It checks
  the settled checkpoint, one provider effect and no second effect after a
  repeated sweep. The fixture switches the node's execution view to reproduce
  handback while TLC covers the lease transition.

The deadline reaction producer, its sweep and its completion callback are
deleted. Single, merged and busy-injected completions no longer call into the
hold table through `note_intake_turn_completed_via_shared`. Native completion
retains its ordinary receipt path at
`src/services/discord/turn_finalizer/terminal_handler.rs:565`. The warning
tests and the superseded remote-refusal test have removal entries in
`scripts/ci/test-removal-justifications.txt`.

## Agy print ownership (#8621, S1)

| Model transition | Code |
| --- | --- |
| `AgyInit`, `AgyBoot` | `src/cli/dcserver.rs:896`, `src/cli/dcserver/startup.rs:4` |
| `AgyAccept`, `AgyHold` | `src/services/stream_json_cli/child_ownership/unix.rs:196`, `src/services/stream_json_cli/child_ownership/unix.rs:375` |
| `AgyRecord` | `src/services/stream_json_cli/child_ownership/unix.rs:292` |
| `AgySpawn` | `src/services/stream_json_cli/child_ownership/unix.rs:384` |
| `AgyCrash` | `src/services/discord/inflight/restart_mark_tests.rs:278` |
| `AgyRequest` | `src/services/stream_json_cli/child_ownership/unix.rs:145` (FIFO) and `src/services/stream_json_cli/child_ownership/unix.rs:27` (own-group signal) |
| `AgyConfirm`, `AgyRemove` | `src/services/stream_json_cli/child_ownership/unix.rs:128`, `src/services/stream_json_cli/child_ownership/unix.rs:166` |

| Entry point | Code |
| --- | --- |
| Normal agy runner | `src/services/stream_json_cli/dialects/agy.rs:20` → `src/services/stream_json_cli/runner.rs:122` |
| Recorded agy runner | `src/services/stream_json_cli/dialects/agy.rs:37` → `src/services/stream_json_cli/runner.rs:122` |
| Boot | `src/cli/dcserver.rs:904` |

### Reuse audit

- `agy_acp/child.rs:151` uses persisted PID identity and numeric group signals. Print recovery requires the nonce-bound FIFO guardian. Both paths use `process::reaping::wait_for_group_exit` with their existing probe semantics.
- `claude_tui/activity/processes.rs:29` probes parent-child ancestry as a veto. An absent child in that table gives no proof that an orphaned group ended.
- `engine/ops/exec_ops.rs:145` configures a group and bounds the wait on a child held by the current process. There is no surviving authority for a later runtime.
- `campaign_execution/resource_admission.rs:35` configures the group and uses the live child's PID for local timeout cleanup. Print uses the same shared group probe and requires a persistent endpoint for recovery.

Boot logs report per-node PPID-1 counts before and after collection, with unmarked counts and separate outcomes for retired and held records. An unmarked process remains in the operational count. Any live PPID-1 agy print after deployment leaves the operational DoD unmet.
