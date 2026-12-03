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
| Periodic catch-up | `src/services/discord/runtime_bootstrap/framework_setup.rs:117` starts the periodic job, which calls catch-up at `src/services/discord/runtime_bootstrap/spawns.rs:590`. |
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

## Agy print ownership (#8621)

[GatewayBootShutdownAgy.cfg](GatewayBootShutdownAgy.cfg) checks that agy can accept input only after the previous generation's group has ended and its record has been retired. The model gives the other node, the unselected generation and the unmarked group explicit target identities. It admits a shutdown exit only after group confirmation and notice custody. TLC reached 294 distinct states for the agy specification and 37 for the existing multi-provider specification.

| Model transition | Implementation |
| --- | --- |
| `AgyInit`, `AgyBoot` | Singleton acquisition and ownership initialization at `src/cli/dcserver.rs:896` and `src/cli/dcserver/startup.rs:4` |
| `AgyAccept`, `AgyHold` | Boot records checked at `src/services/stream_json_cli/child_ownership/unix.rs:221`; the launch gate checks the result at `src/services/stream_json_cli/child_ownership/unix.rs:421` |
| `AgyRecord` | Guardian readiness, private FIFO, ownership record publication and activation at `src/services/stream_json_cli/child_ownership/unix.rs:322` |
| `AgySpawn` | CLI joins the guardian's group at `src/services/stream_json_cli/child_ownership/unix.rs:439` |
| `AgyCrash` | Parent-only forced death exercised in `src/services/discord/runtime_bootstrap/shutdown_sigterm_tests.rs:461` |
| `AgyFence("SIGTERM")` | `src/services/discord/runtime_bootstrap/shutdown.rs:22` |
| `AgyFence("restart_pending")` | `src/services/discord/runtime_bootstrap/spawns.rs:378` |
| `AgyRequest` | Generation and scope checks at `src/services/stream_json_cli/child_ownership/unix.rs:221`, FIFO identity validation at `src/services/stream_json_cli/child_ownership/unix.rs:165`, and the guardian's own-group signal at `src/services/stream_json_cli/child_ownership/unix.rs:29` |
| `AgyConfirm` | The group has no executing members at `src/services/stream_json_cli/child_ownership/unix.rs:148`. Zombies cannot execute, and the live runtime also waits on its guardian at `src/services/stream_json_cli/child_ownership/unix.rs:380`. |
| `AgyRemove` | Atomic record retirement at `src/services/stream_json_cli/child_ownership/unix.rs:191` |
| `AgyNotice` | Exact inflight partial-response handoff at `src/services/discord/inflight/restart_mark.rs:201` or confirmed terminal replacement in `src/services/discord/turn_bridge/terminal_outcome_delivery/cancel_prompt_replace.rs:271` |
| `AgyExit` | SIGTERM waits at `src/services/discord/runtime_bootstrap/shutdown.rs:33`. The deferred restart waits at `src/services/discord/runtime_bootstrap/spawns.rs:414` before publishing proof. The requester confirms the captured runtime's disappearance at `src/cli/dcserver_restart_wait.rs:160`. |

| Entry point | Ownership and settlement |
| --- | --- |
| Ordinary agy runner, including one-shot execution | `src/services/stream_json_cli/dialects/agy.rs:20` → `src/services/stream_json_cli/runner.rs:122` |
| Recorded agy runner | `src/services/stream_json_cli/dialects/agy.rs:37` → `src/services/stream_json_cli/runner.rs:122` |
| Discord agy print turns | The recorded and ordinary routes register notice custody at `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs:220` and `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs:225`. The ACP route returns before this registration. |
| SIGTERM | `src/services/discord/runtime_bootstrap/shutdown.rs:22` closes admission, and its slot waits for agy group and notice confirmation. |
| `restart_pending` | `src/services/discord/runtime_bootstrap/spawns.rs:378` closes admission, and its slot waits for the same proof before the restart sentinel. |
| Boot | `src/cli/dcserver.rs:904` runs recovery with the singleton before Discord and HTTP admit input. Incomplete local evidence retains its record and holds agy admission. |

- Category ⑥ (TLC). `GatewayBootShutdownAgy.cfg` checks ownership recovery and shutdown custody.
- Category ⑥ (end-to-end). `agy_print_restart_reaps_only_the_previous_local_generation` exercises real process recovery and shutdown.

The Linux and macOS ownership paths log per-node counts before and after boot recovery in `agy --print boot recovery`. Compare `before_ppid1_agy_print` with `ppid1_agy_print` and compare the corresponding `unmarked` fields alongside `reaped` and `held`. Correlate each retirement by `previous_generation` and `run`. A nonzero post-restart count, including an unmarked orphan from an earlier deployment, leaves the operational DoD unmet. The WSL development host `WCJY-Home2` had zero live PPID-1 agy print processes in the local pre-deploy sample. Deployment-node results are pending.
