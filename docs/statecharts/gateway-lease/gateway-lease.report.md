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
`MarkedLeaseStops`. `GatewayBootShutdownMultiLeaseFail.cfg` reproduces the
separate failed-acquisition gap. `GatewayBootShutdownMultiLeaseFailAfter.cfg`
checks that the last provider exits in either release order. A failed
acquisition reads the mark after taking the last slot.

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
| `NStandbyTake` | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs` `spawn_standby_gateway_retry` starts the standby acquisition loop. |
| `NKeepaliveYield` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:804` decides to hand back and `src/services/discord/runtime_bootstrap/gateway_lease.rs:822` releases. |
| `Arrive` | `src/services/discord/router/intake_gate.rs:585` checks for a remote writer before attachments and busy queue effects. `src/services/discord/router/intake_dispatch/writer_hold.rs:4` checks direct admission and its asynchronous placement recheck is at `src/services/discord/router/intake_dispatch/writer_hold.rs:18`. |
| `Deliver` | `run_catch_up_sweep_after_registration` in `src/services/discord/catch_up.rs` runs both sweeps. Both call `recover_messages` in `src/services/discord/catch_up/recovery.rs`, which enqueues under the current owner observation and claim token. |

### Entry points that affect the modeled intake

All Discord entry points for these transitions share the placement or recovery
paths below.

| Entry point | State effect |
|---|---|
| Gateway boot, standby, handback and shutdown | `src/services/discord/runtime_bootstrap.rs:366` selects the boot lease path. `src/services/discord/runtime_bootstrap.rs:467` starts standby retry. `src/services/discord/runtime_bootstrap/gateway_lease.rs:730` requests release via the keepalive. `src/services/discord/runtime_bootstrap/gateway_lease.rs:752` owns the keepalive loop and `src/services/discord/runtime_bootstrap/shutdown.rs:5` owns signal shutdown. |
| PG execution observation at boot and refresh | `src/services/discord/runtime_bootstrap.rs:274` prepares the observation. `src/services/discord/runtime_bootstrap/owner_cleanup.rs:98` refreshes it. `src/services/discord/runtime_bootstrap/owner_execution.rs:115` installs it at boot, `src/services/discord/runtime_bootstrap/owner_execution.rs:197` suspends on a remote observation and `src/services/discord/runtime_bootstrap/owner_execution.rs:202` and `src/services/discord/runtime_bootstrap/owner_execution.rs:238` resume or install the local view. |
| Gateway live text and busy-inject | `src/services/discord/router/intake_gate/gate.rs:38` stops the remote input at the gateway. The early check also protects the busy branch (`busy_inject::offered`) in `src/services/discord/router/intake_gate.rs`. |
| Gateway attachments and direct text dispatch | `src/services/discord/router/intake_gate.rs:499` handles attachment admission. `dispatch_live_text_intake` and `dispatch_o_hold_intake` in `src/services/discord/router/intake_dispatch.rs` admit before moving the O checkpoint. `finish_nonlocal_attachment_admission` handles nonlocal attachments. `finish_deferred` preserves the checkpoint on a writer block and `src/services/discord/router/intake_dispatch/notice.rs:33` returns silently for a remote O writer. |
| Boot history catch-up | `src/services/discord/runtime_bootstrap/recovery_flush.rs:43` calls `boot_catch_up` in `src/services/discord/catch_up/tenure_gate.rs`. The implementation (`boot_catch_up` in `src/services/discord/catch_up.rs`) schedules the retry for provisional tenure. |
| Periodic catch-up | `src/services/discord/runtime_bootstrap/framework_setup.rs:117` starts the periodic job, which calls catch-up at `src/services/discord/runtime_bootstrap/spawns.rs`. |
| Queue-drain catch-up | `src/services/discord/runtime_bootstrap/shared_data.rs:5` wires the retry entry at `src/services/discord/catch_up.rs:416`. |
| Both sweep phases | `collect` in `src/services/discord/catch_up/o_threads.rs` discovers active O children. `candidate_allowed` there skips remote candidates without moving their recovery cursor. `enqueue_recovered_message` there prepares any original attachments and rechecks the owner at enqueue. `recover_messages` in `src/services/discord/catch_up/recovery.rs` calls it for both phases. The `scan_channel` functions in `src/services/discord/catch_up/phase1_sweep.rs` and `src/services/discord/catch_up/phase2_sweep.rs` advance the durable frontier. |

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
[terminal_handler (묶음 A 기록 L565)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/terminal_handler.rs#L565). The warning
tests and the superseded remote-refusal test have removal entries in
`scripts/ci/test-removal-justifications.txt`.

## Historical agy print ownership (#8621, S1)

The print runner, guardian, and their startup and shutdown hooks were removed in #8339. The table records the retired model; it does not describe recorded ACP relay ownership.

[`AgyPrintOwnership.cfg`](AgyPrintOwnership.cfg) checks that prior-generation
groups are gone before accepting agy print work, live local groups retain an
ownership record, and stop requests exclude the other node, other roots and
unmarked groups.

| Model action | Runtime path |
| --- | --- |
| `Boot`, `Accept`, `Hold` | `dcserver::startup::initialize_agy_ownership` runs after singleton acquisition and before intake. `child_ownership::unix::recover` holds agy print admission if it cannot confirm a selected group's exit. |
| `Record`, `Spawn` | `Guardian::start` durably publishes the owner and FIFO identity before `child_ownership::unix::spawn` admits the provider to the group. The standard and routine agy dialects share the runner. |
| `Request`, `GroupExits` | `stop_group` verifies the FIFO identity and writes the run nonce. The guardian sends the signal to its own process group. |
| `Confirm`, `Retire` | `group_is_live` checks for surviving members before `retire` removes the record. The ACP child path shares the bounded wait helper and retains its PID identity probe. |

`agy_print_restart_reclaims_the_previous_group_before_running_a_turn`
launches a real provider fixture and its tool, kills its runtime, and boots
under the same root. It also keeps an unmarked orphan and a live second runtime
as controls, then cancels the new turn and checks that its group is gone.

Boot logs include PPID-1 agy print counts before and after recovery and counts
for unmarked, retired and held cases. The PPID-1 count on deployed nodes remains
an operational check.

## Keepalive transport loss during an active gateway

```mermaid
stateDiagram-v2
    [*] --> Owned
    Owned --> Unknown: Keepalive socket fails and admission closes
    Unknown --> Unknown: DB unavailable or holder unverified
    Unknown --> Unknown: Previous backend PID and start time still hold the lock
    Unknown --> Unknown: Conflicting holder released before inspection
    Unknown --> Owned: PostgreSQL grants a fresh session to this gateway runtime
    Unknown --> Lost: PostgreSQL shows a different holder
    Lost --> RestartRequested: Self-fence requests a process restart
```

`run_bot_spawn_gateway_lease_keepalive` in `src/services/discord/runtime_bootstrap/gateway_lease.rs` owns these transitions. In `Unknown`, the writer admission gate is closed and the hosted writer remains in process. A fresh grant reopens the gate and restarts the provisional history tenure for a non-preferred gateway. Only an observed different holder in this recovery path calls `self_fence_gateway`. The voluntary handback also self-fences after releasing the lease. A same-process socket can see EOF before PostgreSQL observes the upstream close, so one failed `pg_try_advisory_lock` cannot identify the holder as a peer.

The December 8 incidents at 16:39 and 19:50 KST coincided with `deploy-release.sh` restarting the loopback PostgreSQL SSH tunnel at `127.0.0.1:15432`, about two minutes before stopping the old `dcserver`. The LaunchAgent restart closed all four provider sockets. The release build preceded this step. `AdvisoryLockLease` opens a dedicated `PgConnection` from the pool's connection options, so pooled idle eviction, maximum lifetime, and checkout probes do not apply to those sessions. The tunnel phase now keeps a loaded LaunchAgent when the installed executable wrapper and plist match and the canonical SQL probe succeeds. [Incident timeline](https://github.com/itismyfield/AgentDesk/issues/8829#issuecomment-7517014285)

### Lease state after a client-side socket EOF

`GatewayTenureQueue.tla` models a keepalive failure as a client-side EOF. `NLose` moves the gateway to `Unknown` (`nLost`, which closes `NActive`) while `lease` stays `"N"`: the previous backend still holds the lock. `NBackendEnd` frees the lock once PostgreSQL ends that backend, and only then can `NReacquire` or `PAcquire` take it. Earlier, `NLose` set `lease = "free"` at once, so the preferred node could acquire before PostgreSQL saw the close.

TLC 1.7.4 checked the 18 `GatewayTenureQueue` configurations on WSL (`java -workers 2`) before and after this change. Every configuration has the same verdict and the same first violated rule:

| Result | Configurations (distinct states after the change) |
| --- | --- |
| No error | `Design` 4,416; `DesignNoExec` 2,540; `DesignRefused` 6,088; `RepairFailover` 5,876; `Slice1Handback` 1,676 |
| `NoHandledRequeue` (expected) | `Main`, `MainHandback`, `MainNoExec`, `NoGate`, `DesignSlowBoot`, `DesignPReturns`, `Slice1Failover`, `Slice1FailoverFrontGuard` |
| Other expected violations | `DesignKnownGaps` `NoReverseDuplicate`; `DesignKnownGapsFrontGuard` `NoLiveLeftDuplicate`; `R1Refused` `NewInputServed`; `R3Handback`, `R3HandbackNoExec` `NoLeaselessRetryBlock` |

After the reacquire attempt is refused, the holder lookup opens its own connection from the pool's options (`gateway_lease_diagnostics::read_holder`). Because of that, a saturated `PgPool` cannot hide a peer holder, and the keepalive still self-fences.

### Heartbeat and grant-epoch fence

`GatewayLease.tla` acquire/yield and `GatewayTenureQueue.tla` `NLose`, `NBackendEnd`, `NReacquire` and `NTaken` keep the same transitions. `AdvisoryLockLease::try_acquire_with_application_name` assigns the PostgreSQL grant epoch only when the advisory session wins. `AdvisoryLockLease::ping` renews that session's idle timeout; client-side EOF or projected expiry does not release another session's lock. `OwnershipGate::{begin_gateway,refresh_gateway,suspend_gateway,resume_gateway,close_gateway}` projects that authority for writer admission. A late heartbeat or old gateway task cannot reopen a newer or closed runtime.

Gateway heartbeat remains 15 seconds with a default 300-second PostgreSQL idle expiry. The cluster leader uses the same session grant/heartbeat mechanism with idle expiry no shorter than three heartbeat intervals. The separate delivery cell uses a 15-second lease and 5-second heartbeat: a fresh claimant can replace an expired grant, but cannot displace a live grant or change its predecessor's settled delivery evidence. These correspondences were traced in code; TLC was not rerun for the grant-epoch fences.

### Post-deploy observation

Watch the next three deploys that ship a release build together with the PostgreSQL tunnel phase. For each deploy, list every custody notice the watch posted (`intake_notice_posted`, or a `Posted` journal entry). Each notice must meet one of these conditions:

- If its input was delivered or cancelled, the notice is gone from Discord. Proof is a successful deletion (`intake_notice_cleared`, or a `Cleared` journal entry) plus a Discord history read showing the message is absent.
- If its input is still held, the notice is still visible.

`DeleteUnavailable` (for example, a 403) does not count as a pass. It means the notice may still be visible, so the Discord history read decides that case. Any delivered or cancelled input whose notice is still visible fails the deploy. So does any `intake_notice_cleared` logged before the owner settled or cleared that input. One failure means the boot-custody change is not done.
