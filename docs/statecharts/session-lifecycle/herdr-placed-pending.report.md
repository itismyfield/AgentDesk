# Herdr placed Pending recovery

Refs #8513

TLC checked the baseline [HerdrSession.cfg](HerdrSession.cfg) and both placed-Pending configurations in 11 runs. [HerdrSessionPlacedBefore.cfg](HerdrSessionPlacedBefore.cfg) reproduced `PlacedProgress` at the eligible front or clear. [HerdrSessionPlacedFixed.cfg](HerdrSessionPlacedFixed.cfg) passed progress to Retired, delivery of the retained front after recovery, and notice progress at the retry cap. The safety invariants check zero closes against a live provider, at most one successor and delivery of the original, and at most one notice. The model treats a fresh shell or provider read and the subsequent host effect as separate actions.

## Model transitions

All code coordinates are relative to the repository root.

| Transition in [HerdrSession.tla](HerdrSession.tla) | Code |
| --- | --- |
| `PLaunch`, `PCreate` | `src/services/herdr_launch.rs:436`, `:552`, `:594` |
| `PPlace` | `src/services/herdr_launch.rs:637` |
| `PGap` | `src/services/herdr_launch.rs:661`, `src/services/claude/herdr_turn/handoff.rs:160`, `src/services/discord/router/message_handler/provider_dispatch/start_failure.rs:445` |
| `PEvidence`, `PLate`, `PProbe` | `src/services/herdr_launch.rs:755`, `src/services/claude/herdr_turn/pending.rs:28` |
| `PVetoLive` | `src/services/session_host/herdr_gate/placed_pending.rs:121` and `:181` |
| `PBind`, `PDeliver` | `src/services/claude/herdr_turn.rs:931`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1005` and `:1041` |
| `PEligible` | `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:204`, `src/services/discord/queue_io/input_owner/pending_recovery.rs:26`, `src/services/discord/commands/control/clear_teardown.rs:230` |
| `PFence`, `PClose` | `src/services/discord/herdr_terminate/never_started.rs:90`, `src/services/discord/herdr_terminate.rs:605`, `src/services/session_host/termination.rs:27` |
| `PConfirm`, `PRetire` | `src/services/session_host/herdr_gate/placed_pending.rs:63`, `src/services/discord/herdr_terminate/never_started.rs:164`, `src/services/discord/herdr_terminate.rs:237` and `:616`, `src/services/discord/queue_io/input_owner/pending_recovery.rs:91` |
| `PWithheld` | `src/services/turn_orchestrator/queued_head/v2/retry_wait.rs:156`, `src/services/discord/queue_io/input_owner/pending_recovery.rs:64` |
| `PCrash`, `PBoot` | `src/services/session_host/herdr_gate/placed_pending.rs:121` persists the endpoint, pane, nonce, server and root before close. `src/services/discord/queue_io/input_owner/cold.rs:37` restores the wait due. `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:1005` re-enters recovery. |

## Entry points

| Entry | Placed Claude Pending with no launch evidence | Unplaced Pending, root replacement and termination switch OFF |
| --- | --- | --- |
| First Claude launch and subsequent front | The first `NoneYet` arms `PendingUnproven`. A later claim that consumed its due can close its exact never-started pane. End observation and the Retired CAS precede wait release. The original stays with the front through the next launch. | Unplaced uses the existing lease and adopt/retire path. A different server, changed root or occupied shell holds the placed row. Switch OFF allows ordinary evidence probing and a notice at the cap. |
| User `!clear` and routed owner cleanup | Both use the same log, fence and close proof. User clear resets the selector after retirement. Routed cleanup can re-observe a previously retired close before finishing. | Unplaced stays outside termination. Bound root replacement uses the existing clear recovery. Switch OFF refuses hosted termination. |
| Boot reconciliation and recovered front | Reconcile observes the row. A restored front consumes its stored due and can re-observe a close issued before the restart. | Reconcile keeps its existing outcomes for unplaced, missing and replaced hosts. Switch OFF leaves the recovered front to probe or notify. |
| Operator terminate, pane override, HTTP force and explicit restart | Existing execution-evidence contracts apply. | Existing identity and switch checks apply. |
| CLI retire and Missing row repair | Existing read-only retirement applies. A lone shell without recorded root evidence is unproven there. | A verified missing pane can follow existing retirement. Bound root-replacement recovery keeps its own proof. |

| Host | Close authority |
| --- | --- |
| tmux | Existing managed reset and termination paths. No placed-Pending warrant. |
| Herdr | The existing `InteractiveSessionHost::terminate` consumes the warrant tied to the exact endpoint, pane and nonce fence. The adapter rechecks the labeled workspace and lone shell, then uses the existing pinned close. The service re-observes pane and root absence before CAS. |

New Rust test `placed_unproven_pending_recovery_pg` covers categories ① and ②. The fake launch returns create success and `NoneYet`. The table checks the same original reaching one fresh launch, user clear succeeding, and a late live provider staying open across two capped retries with one notice.
