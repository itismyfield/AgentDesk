# External Herdr session adoption

`HerdrExternalAdoption` follows one pane that an operator started outside AgentDesk, two candidate threads and one node that can restart. Coordinates are for the change that adds this report (#8265). `HerdrSession` and `HerdrRestart` cover only executions AgentDesk launched, so their terminate and relaunch transitions do not apply here.

The chart is drawn by hand from the model. The TLC table is measured.

## Transitions

| Transition | Model action | Code | Rule |
|---|---|---|---|
| None -> Bound | `Check`, `Commit` | `src/services/discord/external_adopt.rs:380`, `src/db/dispatched_sessions/hosted_execution/external.rs:205`, `src/db/dispatched_sessions/hosted_execution/external.rs:120` | Locks in the order thread, pane, provider session; one transaction writes owner and session rows |
| Bound -> Connected | `Restore`, `Reconnect` | `src/services/discord/external_adopt.rs:446`, `src/services/session_host/adopted.rs:67`, `src/services/tui_o/writer/host/first_init.rs:301` | Registry, permit, then binding log and output store from the pinned offsets |
| Connected -> Hold | `Disconnect` | `src/services/session_host/pane_state.rs:19`, `src/services/discord/external_adopt.rs:634` | Unreachable server or unproven end keeps row and ownership |
| Connected output | `Produce`, `Post` | `src/services/tui_o/writer/rotation/adopted_children.rs:38`, `src/services/tui_o/writer/rotation/claude_boundary.rs:332` | Parent and child transcripts share one writer and its message seals |
| Connected input | `Queue`, `Admit`, `Write` | `src/services/session_host/herdr_gate.rs:1144`, `src/db/dispatched_sessions/hosted_execution/record.rs:114` | Adoption-time server witness, pinned process and conversation at the judgment; the Bound row and its owner are held in PostgreSQL until the write returns |
| Bound -> Closing | `Close` | `src/services/discord/external_adopt.rs:552`, `src/services/session_host/herdr_gate.rs:177` | Refused while a mutation is in flight; no new write after the fence |
| Closing -> Bound | `Reopen` | `src/services/discord/external_adopt.rs:544` | A failed drain or refused retirement reopens input |
| Closing -> Retired | `Retire` | `src/services/cluster/intake_router_hook/owner_record/plan.rs:273`, `src/db/dispatched_sessions/hosted_execution/external.rs:294` | One transaction: row, owner release, open input cancel, unbind notice |
| Bound -> Retired, offline | outside model: operator asserts the node is gone | `src/services/discord/external_adopt.rs:619` | Database only; the retirement waits for a write already holding the row and refuses every later one, on any node |
| Restart | `Restart`, `Restore` | `src/services/discord/runtime_bootstrap/owner_execution.rs:151`, `src/services/session_host/adopted.rs:88` | Bound rows restore the registry; the output permit also needs the server, process and conversation proof |
| External exit | `Exit`, `ReplaceServer`, then `Close`, `Retire` | `src/services/discord/runtime_bootstrap/owner_cleanup.rs:125`, `src/services/discord/external_adopt.rs:646` | The permit proof names the end or the moved conversation; remaining output is drained, then the row retires without a close call |

## Session cores (#7583)

An external Claude session on Herdr Core (hc) or rex goes through the same actions and the same transactions. One transition differs, and the constant `ServerOwnsPane` selects it.

| Action | Herdr (`TRUE`) | hc, rex (`FALSE`) |
|---|---|---|
| `ReplaceServer` | The server owns the pane, so a new server ends it | The terminal can outlive its server, so the pane stays live |
| `Check`, `Admit` | Same server and same process | Same process and conversation; the server is only required not to change during one read |

hc keeps its terminals when only the core restarts (`docs/design/i8834-official-protocol-relay.design.md:614`). This is not measured on rex; a restart that does end the terminal is `ReplaceServer` followed by `Exit`.

| Transition | Code for hc and rex |
|---|---|
| None -> Bound | `find_external` in `src/services/session_host/herdr/external_probe.rs`, `external_execution` in `src/services/session_host/registry.rs` |
| Bound -> Connected, Restart | `adopted_pane` in `src/services/session_host/registry.rs`, for the first connection and for the boot |
| Connected input | `CoreExecution::admitted` in `src/services/session_host/registry.rs`, inside the same held row and owner |
| Terminate | `CoreExecution::closable` in `src/services/session_host/registry.rs` refuses an adopted session |

## Entry points that must refuse an adopted session

| Entry | Code |
|---|---|
| Thread's first ordinary owner claim | `src/services/cluster/intake_router_hook/owner_record.rs:186` |
| Owner adoption of a legacy session | `src/services/cluster/intake_router_hook/owner_record/adoption.rs:35` |
| Hosted row install and state change | `src/db/dispatched_sessions/hosted_execution.rs:491` |
| Provider session resume | `src/services/session_resume.rs:405` |
| Thread host launch | `src/services/session_host/thread_launch.rs:103` |
| Codex pane replacement | `src/services/codex/herdr_turn/replacement.rs:54` |
| Replaced server recovery | `src/services/discord/herdr_terminate/root_replaced.rs:16` |
| Operator terminate | `src/services/discord/herdr_terminate.rs:636` |
| Audited host termination | `src/services/termination_audit/host_terminate.rs:85` |
| Idle cleanup | `src/services/session_host/idle_cleanup.rs:113` |
| Clear | `src/services/discord/commands/control.rs:592` |
| Restart command | `src/services/discord/commands/restart/herdr.rs:215` |
| Admin host guard | `src/services/discord/admin_host_guard.rs:135` |
| Previous provider session cleanup | `src/services/discord/previous_provider_session.rs:413` |
| Worktree isolation | `src/services/discord/router/message_handler/provider_isolation.rs` |
| Row deletion | `migrations/postgres/20261222192526_sessions_external_adoption.sql:36` |

## Invariants

- `NeverTerminated`: AgentDesk never closes or restarts the pane.
- `SingleBinding`: one pane is bound to at most one thread.
- `PostedAtMostOnce`: one output unit is posted at most once.
- `NoWriteAfterClosing`: no input reaches the pane after the closing fence.
- `NoRelaunch`: input to a retired thread is refused and starts nothing.
- `RetiredDrained`: a retired thread has no registry entry and no input in flight.
- `RetiredInputSettles` (PROPERTY): input queued for a retired thread is eventually settled.

Weak fairness covers output, restore and settlement. Strong fairness covers closing after the pane ended and retirement. Nothing assumes that an unreachable server returns.

## Checked configurations

| cfg | what is removed | broken, as expected |
|---|---|---|
| HerdrExternalAdoption.cfg | nothing | - |
| HerdrExternalAdoptionCore.cfg | nothing; the terminal outlives its server | - |
| HerdrExternalAdoptionNoClaimLock.cfg | locks around the adoption check | SingleBinding, PostedAtMostOnce |
| HerdrExternalAdoptionNoFence.cfg | waiting for in-flight input before closing | NoWriteAfterClosing, RetiredDrained |
| HerdrExternalAdoptionNoOwnership.cfg | ownership check in cleanup | NeverTerminated |
| HerdrExternalAdoptionNoRetiredCheck.cfg | retired check before launch | NoRelaunch |

TLC 1.7.4 through `scripts/ci/statecharts_tlc.py`: 6 of 6 configurations matched, 18.9 s with three jobs.
The model does not cover message content, parent and child duplicates, or several nodes; `adopted_parent_child_output_exactly_once` in `src/server/routes/dispatched_sessions_tests.rs` covers the duplicates.

## Resume in a new thread (#11414)

`BindSpec` starts before registration. `Register` creates the first durable row. `Observe` samples the original writer, another writer, absence, missing history or an unreadable probe. `TryResume` reads that observation for each attempt. A failure leaves the same conversation registered. Only a managed execution can submit a queued message. `ClearConversation` requests release when the original process changes conversation. `Reboot` preserves the requested release and the answer in progress.

The bound covers two queued messages, one active answer, and arbitrary restarts. `cursor` counts submitted messages, `units` settled answers and `posts` successful posts. Failed delivery counts as settled. The model assumes eventual service and fair settling and release. Message contents, host protocols and OS reads are outside the model.

| Config | Expected result | Observed |
|---|---|---|
| HerdrExternalAdoptionBind | All invariants and ReleaseSurvivesRestart hold | Pass |
| HerdrExternalAdoptionBindBusy | Removing the turn fence violates ReleasedQuiet | ReleasedQuiet |
| HerdrExternalAdoptionBindReopen | Accepting old thread input violates NoOldThread | NoOldThread |

The changed-model run checked all nine configurations, including six for existing live pane adoption. All nine matched the expected results.
