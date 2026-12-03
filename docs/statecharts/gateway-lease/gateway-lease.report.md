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

`Arrive` leaves the original Discord source unread. `UnreadSourcePreserved` checks
that the pending source has neither a user refusal nor a checkpoint advance.
`Deliver` settles it on P for configured home handback. The separate `remote`
record models a channel whose active PG execution owner is N while P serves
the Discord gateway. This execution observation takes precedence over configured
home.

| Model transition | Code coordinate |
|---|---|
| `PRestart`, `NRestart` | `src/services/discord/runtime_bootstrap/shutdown.rs:21` |
| `PBoot`, `NBoot` | `src/services/discord/runtime_bootstrap.rs:168` |
| `PPrepare` | `src/services/discord/runtime_bootstrap/native_input.rs:109`, `src/services/discord/runtime_bootstrap/gateway_lease.rs:234` |
| `PRefuse` | `src/services/discord/runtime_bootstrap/native_input.rs:120` |
| `ClearBlocker` | `src/services/discord/runtime_bootstrap/native_input.rs:125` retries the held restore and observes Ready at `:109` |
| `PAcquire` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:281` |
| `NTryLock`, `NStart` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:379`, `:471` |
| `NYieldEnd`, `NAfterGrace` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:153`, `:183`, `:522` |
| `NStandbyTake` | `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:634` |
| `NKeepaliveYield` | `src/services/discord/runtime_bootstrap/gateway_lease.rs:804`, `:822` |
| `Arrive` | `src/services/tui_o/cutover/intake_route.rs:48` configured home branch, `src/services/discord/router/intake_dispatch/writer_hold.rs:92`, `src/services/discord/router/intake_dispatch/notice.rs:48` |
| `Deliver` | `src/services/discord/catch_up.rs:552` runs both phases. The enqueue paths at `src/services/discord/catch_up/phase1_sweep.rs:737` and `src/services/discord/catch_up/phase2_sweep.rs:470` recheck ownership through `o_threads::enqueue`. |
| `RemoteArrive` | `src/services/tui_o/ownership/execution.rs:137` reads the active execution owner. `src/services/tui_o/cutover/intake_route.rs:44` uses it for routing. `src/services/discord/router/intake_dispatch/writer_hold.rs:103` records the live original in PG before returning the hold. |
| `RemoteHistoryArrive` | Discord stores the message after gateway shutdown (`src/services/discord/runtime_bootstrap/shutdown.rs:21`). The first application read is the history fetch in `src/services/discord/catch_up/phase1_sweep.rs:319`. |
| `RemoteHomeArrive` | With the lease acquired through `src/services/discord/runtime_bootstrap/gateway_lease_recovery.rs:634`, the execution owner admits original Discord inputs through `src/services/discord/router/intake_gate.rs:1389`. |
| `RemoteDiscover` | The restored gateway installs the PG observation in `src/services/discord/runtime_bootstrap.rs:274`. `src/services/discord/catch_up/o_threads.rs:99` retains PG-remote candidates. `src/services/discord/catch_up/phase1_sweep.rs:58` scans from the checkpoint and `src/services/discord/catch_up/o_threads.rs:142` registers eligible original IDs. |
| `RemoteExpire` | `src/services/discord/remote_o_hold.rs:17` inserts a 120-second PG deadline. The query at `:121` selects expired, unwarned rows. |
| `RemoteWarn` | `src/services/discord/runtime_bootstrap/framework_setup.rs:122` starts the sweep. `src/services/discord/remote_o_hold.rs:122` locks each due source and `:155` chooses the reaction from the completion evidence. |
| `RemoteDeliver` | The owner handles live intake or recovers history from `src/services/discord/catch_up.rs:552`. Native terminal settlement at `src/services/discord/turn_finalizer/terminal_handler.rs:565` records the original under the key in `src/services/discord/receipt_settle.rs:91`. Completion of a known hold is also recorded at `src/services/discord/remote_o_hold.rs:72`. |
| `RemoteClear` | `src/services/discord/remote_o_hold.rs:125` checks completed holds, replay receipts, and the original's shared terminal receipt. The reaction lifecycle at `:160` removes a warning that may have been sent. |

| Discord entry | Remote hold and custody | Original source recovery |
|---|---|---|
| Live text and busy bypass | `src/services/discord/router/intake_gate.rs:585` calls `intake_gate/gate.rs:38` before busy outbox or queue effects. `intake_dispatch/writer_hold.rs:11` records the PG deadline with the live message ID. `intake_gate.rs:1389` enters central live intake and `intake_dispatch.rs:594` and `:692` retain the checkpoint. | The authorized writer fetches the original Discord message ID. |
| O-only pre-checkpoint gate | `src/services/discord/router/intake_gate.rs:1305` includes resolved children. `:1393` enters `src/services/discord/router/intake_dispatch.rs:626` before advancing the checkpoint. | The original remains in Discord through the hold. |
| Discord attachments | `src/services/discord/router/intake_gate.rs:638` admits before local download. `src/services/discord/router/intake_dispatch.rs:647` and `:692` retain the checkpoint. | The owner bundles attachments from the original message in `src/services/discord/catch_up/o_threads.rs:207`. A bundle failure keeps recovery retryable. |
| Boot catch-up | `src/services/discord/runtime_bootstrap/recovery_flush.rs:43` calls `src/services/discord/catch_up/tenure_gate.rs:14` or its provisional-tenure retry at `:30`. | Phase one registers PG holds and leaves the checkpoint and pending retries available for the owner. Active O children use the Discord parent proof in `src/services/discord/catch_up/o_threads.rs:84`. |
| Periodic catch-up | `src/services/discord/runtime_bootstrap/framework_setup.rs:117` schedules the sweep that calls `src/services/discord/catch_up.rs:384` from `runtime_bootstrap/spawns.rs:578`. | The same scan finds inputs missed during a restart or gateway reconnect. An existing PG key keeps its deadline. |
| Queue-drain catch-up | `src/services/discord/runtime_bootstrap/shared_data.rs:5` wires `src/services/discord/catch_up.rs:416` with the caller's retry checkpoint. | Both phases recheck ownership at enqueue in `src/services/discord/catch_up/o_threads.rs:217`. If ownership moved to a PG remote writer during the scan, the human original gets a hold and recovery stays retryable. |
| Deadline and completion | `src/services/discord/runtime_bootstrap/framework_setup.rs:122` starts the deadline sweep. `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:1027` and `terminal_outcome_delivery/delivery_epilogue.rs:334` enter the completion callback. | A completed source suppresses a pending warning and clears an existing warning. A repeated gateway event for a closed source reuses its key. |

For configured home, an unregistered child still needs its checked parent and
its presence in Discord's active-thread listing. For a PG owner the persisted
source ID allows the deadline warning directly on the original. A checkpoint
scan reads the full range through a finite snapshot. A channel without a
checkpoint uses the existing recent-message limits.

`foreign_o_input_waits_for_home` is category ② (delivery invariant). On
`e43dc448bfa6ff5245c71b61b7ad47bc8d472729` the configured-home and PG-owner rows
both posted one refusal while their checkpoint and queue counts stayed zero.
The ordinary writer-block row also posted one refusal. The test lives in the
`agentdesk` crate.

TLC 1.7.4 with `GatewayLeaseAfter.cfg` checked `UnreadSourcePreserved` and
`ForeignQueueDrains`: 577 distinct states, 2,093 generated, no errors.
`Before`, `AfterRefused`, and `NoYield` still report temporal counterexamples.

### PG execution owner deadline

`GatewayLeaseRemoteBefore.cfg` violates `RemoteHoldResolves`. P receives the
source while the lease remains on P and N ends in standby. Time passes and
the source remains unread, with zero deliveries and no warning. TLC found
2,745 distinct states (10,729 generated) before reporting the counterexample.

`GatewayLeaseRemoteHistoryBefore.cfg` keeps the live deadline enabled and
violates `RemoteHistoryResolves`. P shuts down, a message arrives while the
lease is free, then P reacquires before N takes over. The history-only source
has no durable hold and stays at zero deliveries and zero warnings.

`GatewayLeaseRemoteFixed.cfg` checks both source resolution properties,
`RemoteNoticeClears`, `LeaseMatchesRuntime`, `RemoteAtMostOnce`,
`RemoteNoticeAfterDeadline`, `RemoteWarningRequiresUnread` and
`LeaseReturnsToPreferred`. TLC matched all eight GatewayLease configurations.

`GatewayLeaseRemoteHandbackBefore.cfg` violates `RemoteWarningRequiresUnread`.
N takes the gateway and answers a source before any hold exists. P reacquires
the gateway, discovers the original in history, and adds a warning at expiry.
The fixed sweep checks `turns` and `turns_archive` for a completed terminal
with the original Discord channel and message key before choosing the reaction.

The deadline chooses the user notification allowed by condition ③. Changing
the active PG owner could revoke an existing execution permit and would require
the owner-transfer and session-retirement protocol. The existing authorized
writer can recover the unread source. When it reaches completion, the warning
reaction is removed. Discord coalesces repeated PUTs from the same bot on the
same message and emoji. PG retains the closed source key across handback and
replay. Host polymorphism does not apply because the deadline belongs to
Discord intake routing and operates independently of the session host.

`foreign_o_input_deadline_warns_once_and_owner_recovers_once_pg` is category ①
(regression) and ② (delivery invariant). It drives the real PG observation,
live intake, deadline sweep, repeated owner catch-up, and completion recording.

`foreign_o_input_discovered_in_history_warns_once_pg` is category ①
(regression) and ② (delivery invariant). It exercises boot and periodic
catch-up with history-only sources on two pages and checks that each original
gets one warning after the deadline while the recovery checkpoint stays put.
An original answered during takeover has a completed receipt before the
preferred gateway scans the history. The case failed on the unexpected warning
at `09f2c09c05`.

## Boot gate and SIGTERM (#8351 rounds 3-4)

Model: [GatewayBootShutdown.tla](GatewayBootShutdown.tla). One SIGTERM reaches a process whose Claude runtime C has no SIGTERM handler yet. C may be in the native boot gate, in the gateway lease phase after a Ready gate, or out of run_bot after a failed lease or a refusal. With `Providers = 2`, another provider O already runs its handler. While no tokio SIGTERM listener exists, the signal keeps its default action and kills the process.

Rules:
- `NoStartAfterTerm` (INVARIANT): a gate that decides after the shutdown request starts no runtime.
- `BarrierEnds` (PROPERTY): `term ~> (done # "no")`. After SIGTERM, the last slot holder exits or the default action ends the process.

| cfg | Mode / Providers / LeaseEnds / LeaseCanFail | result |
|---|---|---|
| GatewayBootShutdownSingleBefore | `r3` (2b93d60 latch) / 1 / FALSE / TRUE | RED: `BarrierEnds`. The latch removes the default action: after a failed lease, or in an endless preferred wait, nothing exits |
| GatewayBootShutdownSingleAfter | `b` (round 4) / 1 / FALSE / TRUE | GREEN |
| GatewayBootShutdownMultiBefore | `r2` (53de918) / 2 / TRUE / FALSE | RED: `NoStartAfterTerm`, `BarrierEnds` |
| GatewayBootShutdownMultiAfter | `b` / 2 / TRUE / FALSE | GREEN |
| GatewayBootShutdownMultiNoMark | mutation: the gate ignores the mark | RED: `NoStartAfterTerm` |
| GatewayBootShutdownMultiNoHandoff | mutation: C's handler hears only its own stream | RED: `BarrierEnds` |
| GatewayBootShutdownMultiNoExit | mutation: a slot the gate gives up never exits | RED: `BarrierEnds` |
| GatewayBootShutdownMultiLeaseFailBefore | `r2` / 2 / TRUE / TRUE | RED: `NoStartAfterTerm`, `BarrierEnds` |
| GatewayBootShutdownMultiLeaseFail | `b` / 2 / TRUE / TRUE | RED: `BarrierEnds`. Known gap, present since b012692: O takes its slot first, then C's failed lease does run_bot's raw `fetch_sub` on the last slot without exiting. `run_bot` is census-pinned, so this round leaves it |
| GatewayBootShutdownMultiStuckLease | `b` / 2 / FALSE / FALSE | RED: `BarrierEnds`. Known gap, present since b012692: with a peer handler, preferred-poll does not read the mark and can wait forever behind a suppressed handback |

`Refusable = TRUE` in every config.

### Entry points that take SIGTERM or a barrier slot (round-4 head)

| Entry point | Code | Model |
|---|---|---|
| native gate | `runtime_bootstrap.rs:301-303` → `native_input.rs:33` reads the mark (`boot_sigterm::watch`), checked after each attempt `:101-104`, sleep raced `:137-144` | CAttempt / CWaitEnd / CRetry |
| gate stop | `boot_sigterm.rs:45-48` `stop_before_start` → `release_boot_slot` `:27-43` (CAS once; exit only for the last slot after SIGTERM) | Take |
| refused runtime | `native_input.rs:119` → `release_boot_slot` | CAttempt refused branch |
| failed gateway lease | `runtime_bootstrap.rs:368-372` raw `fetch_sub` (unchanged; `run_bot` is pinned by `check_legacy_supervision_census.py`) | CLeaseFail |
| utility bot skip | `runtime_bootstrap.rs:192` raw `fetch_sub` before any SharedData (unchanged) | not modeled |
| preferred-poll wait | `gateway_lease.rs:229-319` (reads only its own `shutting_down` `:297` and the restart file) | CLeaseStart / CLeaseEnd fairness |
| SIGTERM handler install | `runtime_bootstrap.rs:334` (worker), `:410` (gateway), `:455` (standby) | CLeaseStart → started |
| SIGTERM handler | `shutdown.rs:14-54`: `legacy_sigterm` `:21`, mark `:22`, CAS + last `exit(0)` `:37-56`; signal stream registered when the handler is spawned (`:10` → `:93-96`), then raced with the mark `:109-117` | OHandle / CHandle |
| process mark | `boot_sigterm.rs:7-16` (static `watch`; registers no signal) | `mark` |
| deferred restart slot | `deferred_restart.rs:94` CAS, `:121-131` `fetch_sub`, `:195-208` rollback `fetch_add`; final `exit(0)` `spawns.rs:366-395` | not modeled (no SIGTERM) |
| per-runtime flag / shared barrier | `shared_data.rs:163-180`, `shared_state.rs:617-621`, flag writers `:728-774` | model premise |
| startup sigaction | `cli/dcserver_decision_boot.rs:68-87` (installed and restored during decision boot, before run_bot) | not modeled |
