# Gateway tenure and the standby queue (#8518)

Code SHA: `a24c4afea8bd85bf8c0ff1a0f0f1f349104fa31d` (Main). The Design and Slice1 configs describe the #8518 r4 design (slice S1 = D1 alone), not landed code. The R3 configs replay the rejected r3 slice.
Model: [GatewayTenureQueue.tla](GatewayTenureQueue.tla), view [gateway-tenure.view.mjs](gateway-tenure.view.mjs), chart [gateway-tenure.chart.mmd](gateway-tenure.chart.mmd) (Main bug paths only; every config exceeds the 500-state chart budget).
One provider, the preferred node P and the non-preferred node N, and two Discord inputs: `old` was taken by P before the window, `new` is posted later.
Each item queued on N keeps its source: live (gateway or forwarded intake), catch-up in a provisional tenure, or catch-up in a settled tenure.

## Rules

Issue scope:
- `NoHandledRequeue`: N never queues from history an input P completed, or is running and will finish.
- `NoCatchUpResidue`: no catch-up item of a provisional tenure, nor a settled-tenure catch-up item for an input P handled, is left for a self-fence or a crash to persist.
- `NoDuplicateRun`: N never starts a catch-up item P completed, or is running and will finish.
- `NoSilentRerun`: N never starts a catch-up item it left on disk behind another node's tenure.
- `NewInputServed` (PROPERTY): a posted input is completed by some node, unless no node can ever run it.

- `NoUnsettledDrop`: the one-time cleanup never removes a queued input P has not handled from automatic recovery.
- `NoLeaselessRetryBlock`: a runtime that never takes a lease (gate epoch stays None) keeps its catch-up retry.

Outside this change (known gaps on main and in the design):
- `NoLiveLeftDuplicate`: N never starts a live input it left behind that P then ran.
- `NoReverseDuplicate`: P never starts an input N already ran.

## Results (TLC 1.7.4, each rule run alone)

| cfg | Mode / NCanExec / other | result |
|---|---|---|
| GatewayTenureMain | `main` / TRUE | RED: the four issue invariants |
| GatewayTenureMainHandback | `main`, deploy restarts only | RED: the four issue invariants |
| GatewayTenureMainNoExec | `main` / FALSE (mac-mini Claude on 11-28) | RED: `NoHandledRequeue`, `NoCatchUpResidue` |
| GatewayTenureR3Handback | `r3` slice, deploy restarts only | RED: the four issue invariants, `NoUnsettledDrop`, `NoLeaselessRetryBlock` |
| GatewayTenureR3HandbackNoExec | `r3` slice / FALSE | RED: `NoHandledRequeue`, `NoCatchUpResidue`, `NoUnsettledDrop`, `NoLeaselessRetryBlock` |
| GatewayTenureSlice1Handback | slice S1 (D1 only), deploy restarts only | GREEN, `NewInputServed` holds |
| GatewayTenureSlice1Failover | slice S1, P can die or be refused | RED: `NoHandledRequeue`, `NoCatchUpResidue`, `NoDuplicateRun` (failover path; every residue follows a requeue D4 would stop, and D4 is deferred) |
| GatewayTenureDesign | `design` / TRUE | GREEN, `NewInputServed` holds |
| GatewayTenureDesignNoExec | `design` / FALSE | GREEN, `NewInputServed` holds |
| GatewayTenureDesignRefused | `design` / TRUE / Refusable | GREEN, `NewInputServed` holds |
| GatewayTenureR1Refused | `r1` (settle only when P is offline) / Refusable | RED: `NewInputServed` |
| GatewayTenureNoGate | design without D1 | RED: the four issue invariants |
| GatewayTenureDesignSlowBoot | `design`, P's boot outlasts T | RED: the four issue invariants (rare edge) |
| GatewayTenureDesignPReturns | `design`, a dead or refused P comes back later | RED: the four issue invariants (rare edge: failover, then recovery) |
| GatewayTenureDesignKnownGaps | `design` | RED: `NoLiveLeftDuplicate`, `NoReverseDuplicate` (present on main) |
| GatewayTenureDesignKnownGapsFrontGuard | `design` / FrontGuard | RED: `NoLiveLeftDuplicate`; `NoReverseDuplicate` holds |

`NoUnsettledDrop` and `NoLeaselessRetryBlock` hold in every config except the R3 ones.
With faults switched off, R3Handback still breaks `NoCatchUpResidue` along one deploy restart:
P restarts, P's process comes back, N takes the free gateway, N settles (P's heartbeat is past the 30 s TTL),
P asks for the gateway, N queues from history, N hands back (release, then self-fence). Slice S1 has no such path.

## Shared completion check in catch-up

The repair projects the code based on `6be1487200d5e12b28ab1641eef8accd8a8cf821`. The two failover configs enable the existing execution-front guard and vary the shared completion check at catch-up enqueue.

| Config | TLC 1.7.4 | Distinct states |
|---|---|---:|
| [GatewayTenureSlice1FailoverFrontGuard](GatewayTenureSlice1FailoverFrontGuard.cfg) | `NoHandledRequeue` and `NoCatchUpResidue` break. `NoDuplicateRun` holds. | 7,740 |
| [GatewayTenureRepairFailover](GatewayTenureRepairFailover.cfg) | All seven configured invariants hold, including `NoHandledRequeue`. | 5,876 |

The shortest `NoHandledRequeue` counterexample starts with the preferred node's completed input. The preferred node dies, the standby acquires and settles the lease, then catch-up queues the completed input. With the repair, a shared `completed` receipt prevents that enqueue in either catch-up phase. This projection assumes a readable receipt and leaves the preferred node's later return and operator handoff outside the failover scenario.

## Main counterexamples, replayed against code

| Step | Code |
|---|---|
| the main node restarts | deploy restart; the advisory lock ends with its session (`gateway_lease.rs:343-356`) |
| the standby node takes the free gateway and restores its disk queue | `gateway_lease_recovery.rs` `spawn_standby_gateway_retry` or `gateway_lease.rs:500-528` (P not waiting `:161-163`, `:206-212`); restore `recovery_flush.rs:48` -> `queued_recovery.rs:76`, `:57` |
| the standby node queues an input from channel history | `recovery_flush.rs:43`, `spawns.rs`, `mailbox_ops.rs:286` (removed, #9307) -> `catch_up.rs:481`; only N's queue and ledger are read (`classification.rs:109-161`, `phase2_sweep.rs:128-149`) |
| the standby node starts a queued input | `kickoff_idle_queues` in `recovery_flush.rs` / owner drive -> `start_owner_front` in `intake_dispatch/queued.rs`; the only cross-node guard is its `turn_completed` check |
| the standby node hands the gateway back and restarts | `gateway_lease.rs:787-818` -> `self_fence_gateway` `:627`, drain `:664`, log `:675` |
| N settles while P restarts (R3Handback) | r3 rule `offline -> settled`; offline = heartbeat older than `lease_ttl_secs` 30 s (`node_registry.rs` `list_worker_nodes`); the deploy has no bound on that gap (`scripts/deploy-release.sh` 및 `scripts/e2e/post_deploy_smoke.sh`) |
| a runtime without a lease takes its catch-up retry (R3) | gate starts Lost with no epoch (`tui_o/ownership.rs:8-30`) and only `gateway_lease.rs:752-753` arms it; r3 read None as lost |
| the one-time cleanup archives a queue file (R3) | items alone make a V2 file an owed recovery (`queued_head/compat.rs:28-48`, `queued_recovery.rs:88-99`, `:123-155`) |
| the main node's provider refuses to start (R1Refused) | `native_input.rs:120-124`: P stays online and never publishes the waiter |

Observed on 11-28 13:26Z (mac-mini log): acquire, `CATCH-UP phase2: recovered 1`, `owner front not delivered … owner_front_not_admitted`, `persisted 13 pending queue item(s) before self-fence`. That is the MainNoExec result. A run of a restored item on N is a code path, not an observation: mac-mini could not run Claude.

## Catch-up age window (GatewayTenureAge)

A second small model, [GatewayTenureAge.tla](GatewayTenureAge.tla), counts time in 30 s units: the tenure first refuses history,
settles T = 150 s later (`SETTLE_AFTER`, `catch_up/tenure_gate.rs`), and the first sweep runs within one 60 s poll (`spawns.rs`).
Phase 1 drops a message older than 300 s (`catch_up.rs` `max_age`, `classification.rs` TooOld) and its frontier hides it from phase 2.

| cfg | Credit | result |
|---|---|---|
| GatewayTenureAgeBefore | the sweep sees the raw age | RED `NoTenureAgeOut`: a message 300 s old when the tenure first refused is 450 s old at the settled sweep and ages out |
| GatewayTenureAgeAfter | the sweep subtracts the part of the message's life spent in the wait | GREEN `NoTenureAgeOut`, `NoRevival` (a message already past 300 s apart from the wait still ages out) |

## Not modelled

The sweep's own steps (the tenure is checked when a sweep starts), two live gateways while N re-acquires, the handback breaker,
and an operator restart of a refused P. The one-time cleanup is modelled only as the rejected r3 archive; the r4 cleanup only lists files.
