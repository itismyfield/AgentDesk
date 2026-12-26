# Thread child store retirement model

`WriterThreadRetire.tla` models one recorded thread child from the `thread_gc` judgement of its session row to a retired store and the next input, written against `ed19fbbb54`. `WriterThreadActive.tla` keeps its coarse `GcDelete`/`Retire` steps; this model splits them into the steps the code takes.

Values come only from the entry table below. `Observe` is the pin taken before the row delete, `GcDelete` the conditional SQL delete, `Begin`/`Debt`/`Stop`/`Write`/`Confirm` the owner's transition, `Arrive` every input placement or claimed-row boundary, `Supersede` the mark replacement by that input, `Boot` the store read at process start.

## Entry table

| Step | Code |
|---|---|
| GC judgement, pin before delete (`Observe`) | `src/services/dispatched_sessions/hosted_cleanup/thread_gc.rs:48,68` (`collect`), `ChildStore::pin` `src/services/tui_o/store/thread_children/child_store.rs:7` |
| GC judgement of a child with no session row (`ObserveRowless`) | `thread_gc.rs:88`, `writer/host/child_retirement.rs:61` (`pin_unused`), `cutover.rs:272`, `channel_policy/children/lifecycle.rs:127` (`unused_child_tickets`), `src/db/dispatched_sessions/thread_gc.rs:54` (no row for the thread) |
| Row delete | `src/db/dispatched_sessions/thread_gc.rs` (`delete_stale_thread_cleanup_row_pg`) |
| Request after the judgement, successor read | `thread_gc.rs:94` (`retire_child_store`), `src/db/dispatched_sessions/thread_gc.rs:47` (`child_retirement_is_current_pg`) |
| Production GC caller | `src/services/discord/runtime_bootstrap/session_gc.rs:10` |
| Handle kept instead of detached | `src/services/tui_o/writer/host/child_retirement.rs:24` (`keep_stoppable`), callers `writer/host.rs:539`, `spawn_execution` and `resume_gateway` in `runtime_bootstrap/o_writer_host.rs` |
| Transition, debt read, stop and join | `writer/host/child_retirement.rs:100` (`retire_child`), `writer/host.rs:606` (`stop_and_join`) |
| Generation and epoch compare, mark publish | `src/services/tui_o/channel_policy/children/lifecycle.rs:139,166` |
| Mark write and read | `src/services/tui_o/store/thread_children/lifecycle.rs:31,46` |
| Boot rehydration | `channel_policy/children/lifecycle.rs:52`, called from `children.rs` `seeded_from_store` |
| Input: placement, claimed row (`Arrive`, `Replay`) | `src/services/tui_o/cutover.rs:279` (`claimed_child_input`), `:330` (`claim_for_placement`), `cutover/intake_route.rs:71` (`routed_home_ready`), `:177` (`route_claimed`), `cutover/intake_route/input.rs:80,100`, `src/services/cluster/intake_worker/o_input.rs:76,78` |
| Input: thread start by a routine, handoff worker, HTTP `turn/start` or requester wake (`Arrive`) | `src/services/discord/health/thread_turn.rs:173` (`wait_start_ready`), callers `health/routine_delivery.rs:141`, `agent_handoff/thread_worker.rs:77`, `src/server/routes/agents_turn_target.rs:434` |
| Input: queued front, also replayed after a restart (`Arrive`, `Replay`) | `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:194` (`writer_boot_held`, through placement), `:887` (`start_granted_front`) |
| Input: Decision and A2UI cold delivery (`Arrive`) | `src/services/discord/health/turn_deliver/prepared.rs:118` |
| Supersede | `channel_policy/children/lifecycle.rs:197,220` |
| Writer and refresh candidacy | `cutover.rs:48`, `runtime_bootstrap/owner_execution.rs:107,470`, read-only hold `cutover/intake_route.rs:264` |

## Rules

| Rule | Meaning |
|---|---|
| `ExactlyOnce` | an input is posted once, never twice |
| `NoStalePost` | no writer posts for a retired store or under an older lifecycle generation |
| `RetiredNeedsMark` | a child is retired only with a durable mark of its current generation |
| `MarkHonored` | a durable retirement mark is read as retired by a running process |
| `NoLateMark` | no mark is written for a request an input has overtaken |
| `DebtKept` | no mark is written while captured output is unposted |
| `RequestAfterDelete` | only an exact row delete, or a child with no session row that got no input in this process, makes a request |
| `RetireResolves` (liveness) | a request ends retired or visibly refused; a crash loses it |
| `RowlessJudged` (liveness) | a child with no session row and no input in this process is judged for retirement |
| `InputAnswered` (liveness) | an input after retirement is posted by the new generation's writer |

Fairness is weak fairness on `Replay`, `ObserveRowless`, `Supersede`, `StartWriter`, `Post`, `OldEnd`, `GcDelete`, `Begin`, `Debt`, `Stop`, `Write`, `Confirm` and `Boot`. No SYMMETRY. Bounds: two inputs, two GC judgements, one crash, one unit of owed output.

## Results

Plain TLC 1.7.4 through `scripts/ci/statecharts_tlc.py --base HEAD~1 --jobs 4`, 9 configs, 30.0 s, on 2026-11-13.

| cfg | distinct states | result |
|---|---:|---|
| WriterThreadRetireBefore | 814 | `RetireResolves` broken: no owner consumes a GC success |
| WriterThreadRetireFixed | 2400 | GREEN, both liveness properties included |
| WriterThreadRetireNoCas | 562 | `NoLateMark`, `DebtKept`, `MarkHonored`: no generation and epoch compare |
| WriterThreadRetireNoMark | 580 | `RetiredNeedsMark`: retired with no durable mark |
| WriterThreadRetireNoStop | 580 | `NoStalePost`, `ExactlyOnce`: stop without join |
| WriterThreadRetireNoSupersede | 2150 | `InputAnswered`: the next input leaves the mark |
| WriterThreadRetireNoDelete | 13 | `RequestAfterDelete`, `DebtKept`: a refused delete still requests |
| WriterThreadRetireNoRehydrate | 813 | `MarkHonored`: a boot ignores the mark |
| WriterThreadRetireNoDebt | 552 | `DebtKept`: retired over unposted output |

#8484 added the `pending` row state, `Bind`, `Replay` and `ObserveRowless` on 2026-12-25; the counts above are from before that. All earlier configs keep their results, and two were added.

| cfg | result |
|---|---|
| WriterThreadRetireFixed | GREEN with `RowlessJudged`, 9819 distinct states |
| WriterThreadRetireRowOnly | `RowlessJudged`: only session rows are judged, so a child without one is watched forever |
| WriterThreadRetireRowlessSeen | `RequestAfterDelete`, `DebtKept`, `InputAnswered`: a child whose first turn has no row yet is retired under it |

## Before and after

| | Before (`ed19fbbb54`) | After |
|---|---|---|
| Row deleted by `thread_gc` | nothing reaches O; the child stays a writer and refresh candidate | the exact writer generation is stopped and joined, then the store is marked retired |
| Input between the pin and the mark | not applicable | the request is refused or the mark is superseded; the input is held, never dropped |
| Restart over a retired store | not applicable | read back as retired; no writer candidate |
| Next input on a retired store | not applicable | a new generation over the same `init`, ledger and cursors |

## Findings carried into the code

- `NoDelete` and `NoCas` both break `DebtKept`: the gap between the debt read and the mark is safe only because the row is gone and no input arrived. The code therefore pins before the delete, compares the epoch at the transition and again around the mark write.
- `NoStop` breaks `ExactlyOnce` as well as `NoStalePost`: a stop that is not joined lets the old writer finish a POST beside the new generation.
- `Write` and `Confirm` are separate steps because the mark is written with no entry lock held; an input between them is held and then supersedes the mark.

## Scope

One child and one parent. Sibling and parent isolation are checked in the Rust tests. The single-writer-per-channel claim is taken from the existing readiness model, not re-modelled. A retirement request does not survive a crash; the next GC pass judges the child again through its missing session row (#8484).

Logs: `~/.adk/release/lane-runs/hl-20260925/i8118/logs/ob2-tlc`.
