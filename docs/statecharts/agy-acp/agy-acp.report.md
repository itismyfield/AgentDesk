# agy ACP channel session with steering (#8339 design)
<!-- doc-path-refs: removed src/services/discord/inflight/removal/boot_reaper/recorded_recovery.rs src/services/discord/recovery_engine/restart_notice.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs -->

<!-- doc-path-refs: external AcpSessionRuntime.ts -->

Code reference: `5021d25794` (origin/main). The ACP client does not exist yet, so this is a design model. Its counterexamples are checked against the design and against the T3 Code reference behaviour. They are not replayed against current Rust code. The output side (spool → writer → Discord receipt) stays the contract of [WriterAdoption AgySpec](../tui-o-writer/agy-adoption.report.md); in this model it is one receipt-guarded `Settle` step.

Design: [`docs/design/i8339/agy-acp.design.md`](../../design/i8339/agy-acp.design.md). Model SHA256 `2a34e220eaac21b917603230e43634faa5687d4eefcf21e90686843ec85b70e1`. The slice 1 code coordinate of each transition is in [Transitions and code](#transitions-and-code).

## Scope

The model covers one person-driven antigravity destination with two inputs. A person input that arrives while the turn has an open prompt is **steered**: it is written as another `session/prompt`, joins that turn, and is covered by the turn's single terminal post. The turn ends only when none of its prompts is still open.

Each fault happens at most once: one AgentDesk restart, one agy exit, one `!stop`, one `/clear`, one refused `session/resume` and one failed steer prompt.

A failed steer prompt (`SteerErrored`) is either kind from design §6.4.1: rejected before execution, or an unknown outcome. Both are handled the same way, because the scope cut B-noreturn takes out the return to the queue. The input stays a member of the turn and is never sent again. The turn's one post covers it with a notice line, recorded as `noticed`. The kind only picks the wording, so the model does not split it.

A steered input's origin is written ahead into the turn's durable row before its prompt (design §6.2-3). The bridge's in-memory copy learns that origin only at its next stream tick (`StreamTick`, not fair). A stop, `/clear`, child exit or restart may come before the tick. The completion receipt therefore merges the turn's latest durable origins under the same identity and nonce before it commits (§6.2-3a). After a restart, the boot settler reads the durable row itself.

agy is not fair. It may never answer a prompt or a cancel. It may answer the older prompt first (steer) or finish it normally before the newer one (queueing agy 1.4). Only AgentDesk's own steps are fair: spawn, attach, prompt, cancel, watchdog, boot and settle.

The child runs in its own process group, so on Unix an AgentDesk restart may leave it running (`orphan`). Boot must sweep that group (`SweepOrphan`) before it spawns a new child. On Windows the dcserver job object closes the child tree when dcserver ends, so no orphan exists there. The orphan path is a superset of that, so one model covers both platforms. The platform kill calls themselves (Unix group signals, Windows `taskkill /T`) are outside the model (design §5.2-13).

A forced stop (`ForceStop`: a force-kill or session cleanup) can come after a person's `!stop`, also after its `session/cancel` went out. It records its intent before it publishes its cancel. The turn then sends Terminate (`SendTerminate`, fair): the child's own group is killed and its open turns end cancelled. Terminate also goes out when agy's answer closed the turn after the intent was recorded; the turn's own drive sends it on that answer. The mutant `ForceOrder = "cancel_first"` publishes the cancel first and records the intent later (`ForceIntent`); a turn that agy's answer closed in between has no drive left to read it. A child that exits while a cancel is out ends its turn as cancelled too. Each child writes its own record at spawn. A stopped child's exit report (`ExitReported`) can reach AgentDesk after the next child has written its record. Only the report of the child that wrote the current record removes it. The session safety mutant charts (ClearKeeps, LoadLeak, Mutants, NoFence, RerunSent, ReceiptFromMemory and the four Steer charts) set `ForceMode` and `RecordMode` to `"off"`, so their state spaces stay near the old size. The ACP path is picked at boot (`Boot` sets `pathAcp` from the switch; `PathPick = "boot"`). A config reload (`Reload`) turns the switch off in the live snapshot only, and an input not on the ACP path runs as its own `agy --print` turn (`PrintTurn`). The mutant `PathPick = "turn"` reads the live switch at every input, as the code did before. The other charts set `PathPick = "off"` (no reload), so their state spaces stay as they were. A boot sees only durable state:

- the stored session id
- the turn membership written before each prompt (spool `open` and the turn's origin list, steered inputs included)
- the terminal record
- the receipts

## Rules

| Rule | Meaning |
|---|---|
| `AtMostOnePost` | No person input, steered or not, is covered by a second terminal post. |
| `NoDuplicateExecution` | An accepted `session/prompt` is written at most once per input. |
| `NoForeignResponse` | A turn is ended only by responses to its own prompts. |
| `NoPromptToClearedSession` | After `/clear`, no prompt is written to the retired session. |
| `PostOnlyWithDisposition` | A post always has the durable terminal record of the input's turn behind it. |
| `AnswerCoversWholeSteer` | A turn's post is made only after every prompt in it (steered ones included) has been answered. |
| `NoAnswerForRefusedSteer` | A failed steer is never covered as a plain answer: the post that covers it carries the failure notice. |
| `DurableOwner` | An input that was sent is always a member of a turn whose origin list holds it. |
| `NoReviveAfterClear` | An input that had been sent when `/clear` ran is never queued again, also when its steer fails after the clear. |
| `NoMissingOrigin` | Every input a post covered, steered ones included, is named by that turn's receipt (`consumed_origin_ids`). |
| `ChildRecorded` | A running child, or one a restart left running, always has its own record on disk for the sweep. |
| `SessionKeepsPath` | No input goes to `agy --print` while the channel's ACP child is up: the path fixed at boot holds until the next boot. |
| `ForceEndsTurn` (PROPERTY) | A forced stop ends the open turn even when agy never answers its cancel. |
| `ForceEndsChild` (PROPERTY) | A forced stop ends its child, also when agy's answer closed the turn first. |
| `EveryInputSettles` (PROPERTY) | Every accepted input, steered inputs included, is eventually covered by one terminal post: an answer, a failure notice or a cancel notice. |

## Results before S3b

The 20 turn configs ran with `scripts/ci/statecharts_tlc.py`. Each config's broken set matches its `expected.tsv` row. State counts are the full state space of each config with every rule removed (plain TLC, the same method gives the earlier counts for the earlier model).

| Config | What it fixes | Distinct states | Broken |
|---|---|---:|---|
| Design | Resident child in its own group, `session/resume`, steering, a failed steer stays in the turn with a notice, receipt merges durable origins, orphan sweep, watchdog, incarnation fence, forced stop recorded before its cancel and sent after a sent cancel or a closing answer, record removed only by its own child's exit | 197,984 | none |
| DesignLoad | Fallback `session/load` with replay dropped until the load response | 202,398 | none |
| PerTurn | Alternative: one `agy acp` child per turn | 283,265 | none |
| ForceNoWatchdog | No deadline at all: the forced stop alone ends a turn whose cancel agy never answers | 101,588 | none |
| ForceFirstOnly | Mutant: a forced stop after a sent `session/cancel` is not sent as Terminate (no deadline) | 101,588 | `ForceEndsTurn` |
| ForceCancelFirst | Mutant: a forced stop publishes its cancel before it records its intent | 125,751 | `ForceEndsChild` |
| PathBoot | The switch is read at boot; one reload turns it off while the child is up (forced stops and records off) | 69,638 | none |
| PathPerTurn | Mutant: the live switch is read at every input (forced stops and records off) | 86,768 | `SessionKeepsPath` |
| RecordWaiter | Mutant: a stopped child's late exit report removes whatever record is on disk | 91,388 | `ChildRecorded` |
| LoadLeak | Mutant: load replay is forwarded to the channel | 36,339 | `AtMostOnePost` |
| RerunSent | Mutant: boot re-queues the inputs of a turn whose prompts were written | 64,890 | `NoDuplicateExecution`, `NoReviveAfterClear` |
| ClearKeeps | Mutant: `/clear` forgets the id but the live child keeps the old session | 27,294 | `NoPromptToClearedSession` |
| NoFence | Mutant: responses matched by JSON-RPC id alone across incarnations | 34,538 | `NoForeignResponse` |
| NoWatchdog | Mutant: no inactivity or cancel deadline | 101,588 | `EveryInputSettles` |
| SteerEarlyClose | Mutant: the steered first prompt's `end_turn` closes the turn | 31,496 | `AnswerCoversWholeSteer`, `NoAnswerForRefusedSteer` |
| SteerAfterClose | Mutant: an input is steered into a turn whose last prompt already answered | 31,994 | `AnswerCoversWholeSteer`, `NoAnswerForRefusedSteer` |
| SteerErrorRequeue | Mutant: a failed steer is put back in the queue | 54,167 | `NoDuplicateExecution`, `NoReviveAfterClear` |
| SteerErrorSilent | Mutant: the turn post covers a failed steer without its notice | 29,448 | `NoAnswerForRefusedSteer` |
| ReceiptFromMemory | Mutant: the completion receipt uses only the bridge's in-memory origins | 29,448 | `NoMissingOrigin` |
| Mutants | Session safety mutants together (source of `agy-acp.chart.mmd`) | 95,511 | the four session safety rules and `NoReviveAfterClear` |

ForceCancelFirst checks only `ForceEndsChild` with record bookkeeping off, and RecordWaiter only its invariants with forced stops off, so each stays well under the runner's time limit.

ForceFirstOnly and NoWatchdog have the Design state space without the watchdog. ForceFirstOnly keeps `EveryInputSettles` out, because without a deadline it breaks for the `!stop`-only path as in NoWatchdog. With the watchdog the mutant's turn still ends at the cancel deadline (15 s); liveness cannot tell that delay apart, so the process test `a_force_kill_ends_the_acp_child_at_once_and_a_preserving_stop_keeps_it` bounds it.

SteerEarlyClose and SteerAfterClose break `NoAnswerForRefusedSteer` too: the turn is posted before the steer prompt fails, so that post has no notice. In Design, `AnswerCoversWholeSteer` rules out the early post. RerunSent and Mutants also break `NoReviveAfterClear`, because boot re-queues a written input that `/clear` had already met.

### Reachability

Steering, promotion and late exit reports are not vacuous in Design. Six witness invariants were checked alone against the Design constants, and each breaks (TLC exit 12):

- `NoSteeredAnswer`: a steered input is answered by its turn.
- `NoUncertainCovered`: a failed steer is covered by its turn's post.
- `NoMergeOnCancel`: a cancelled turn's receipt names a steered input only through the durable merge.
- `NoPromotion`: a forced stop is pending while the child still runs after `session/cancel` went out.
- `NoLateExit`: an earlier child's exit report is still due while the next child runs with its record.
- `NoSteerFailAfterClear`: a steer that fails after `/clear` is covered by its turn's post. This is the path of the 1d delta review's counterexample, and in Design it ends in one post with no requeue.

The witnesses are in the module and are not part of any committed config.

## Counterexamples

Charts:

- [Session chart](agy-acp.chart.mmd) draws the four session safety bug paths (`AgyAcpMutants`).
- [Steering chart](agy-acp-steer.chart.mmd) draws `AgyAcpSteerEarlyClose`.
- [Steer requeue chart](agy-acp-steer-requeue.chart.mmd) draws `AgyAcpSteerErrorRequeue`.
- [Receipt chart](agy-acp-receipt.chart.mmd) draws `AgyAcpReceiptFromMemory`.

Shortest paths, in the charts' words:

- **ClearKeeps:** spawn → `session/new` → `/clear` → `session/prompt` goes to the retired session. In the design, `/clear` closes or detaches the child.
- **RerunSent:** prompt open → AgentDesk restarts → boot re-queues → a second `session/prompt`. In the design, boot fails the turn with a notice covering all of its member inputs (#8274 §3.2).
- **LoadLeak:** answer posted → agy exits → respawn → `session/load` replays it → second post. The design uses `session/resume`, and the load fallback drops updates until its response (T3 `AcpSessionRuntime.ts:1838-1863`).
- **NoFence:** prompt open → watchdog kills the child's own group → respawn → new prompt → the dead child's buffered response ends the new turn. The design tags readers and pending entries with the child incarnation.
- **SteerEarlyClose:**
  1. prompt open
  2. second input steered ("Turn steered: two prompts open")
  3. agy answers the first prompt `end_turn`
  4. the turn is posted while the steer prompt is still open
  5. the steer prompt then fails, so the earlier post covered it without the failure notice.

  In the design, only the last open prompt's response ends the turn.
- **SteerAfterClose:** prompt answered ("Turn answered, post pending") → the next input joins that closing turn → the turn posts while the joined prompt is open. In the design, an input arriving with no open prompt goes to the queue as today (BusyActiveTurn).
- **SteerErrorRequeue (`NoReviveAfterClear`, 8 steps):** two prompts open → `/clear` → "steer prompt fails; the input is put back in the queue". This is the 1d delta review's counterexample: an input that was a member when `/clear` ran comes back after a late steer error. In the design, a failed steer stays in its turn, and the cancel post that `/clear` causes covers it.
- **SteerErrorRequeue (`NoDuplicateExecution`):** the re-queued steer is written as a second `session/prompt`.
- **SteerErrorSilent:** two prompts open → agy answers the first → the steer prompt fails → the turn posts without the notice line. In the design, the post carries one notice line per failed steer: "not delivered, please resend" or "outcome unknown, not run again".
- **ReceiptFromMemory (`NoMissingOrigin`, 8 steps):** two prompts open (the steer written ahead, no stream tick yet) → agy exits → the turn posts and commits a receipt without the steered input. The `!stop` variant was checked separately with a scratch invariant: two prompts open → `!stop` → `session/cancel` → cancel deadline → the receipt has no steered input (TLC exit 12, not committed). In the design, the receipt merges the durable row under the same identity and nonce (§6.2-3a).
- **ForceFirstOnly (liveness):** prompt open → `!stop` → force-kill → `session/cancel` → the Terminate is never sent and agy never answers. In the design, the turn sends Terminate whenever a forced stop is pending, also after the cancel.
- **ForceCancelFirst (liveness):** prompt open → force-kill publishes its cancel → agy's answer closes the turn → the intent lands with no drive left to read it → the child keeps running. In the design, the intent is recorded before the cancel, and the turn sends Terminate on that answer.
- **RecordWaiter (`ChildRecorded`, 6 states):** spawn → the child exits → respawn writes the new record → the first child's late exit report removes it while the new child runs. In the design, an exit removes only the record its own child wrote.
- **PathPerTurn (`SessionKeepsPath`, 5 states):** an input arrives → spawn → a reload turns the switch off → the next input goes to `agy --print` while the ACP child is still up. In the design, the switch is read once at boot (`bootstrap.rs:86`), so the reload changes nothing until the next boot.
- **NoWatchdog (liveness):** `!stop` → `session/cancel` → agy never answers → "Prompt open, cancel sent" forever. The design kills the child's own group after the cancel deadline (15 s) or the inactivity deadline (15 min).

## Transitions and code

Coordinates at this slice's head. "Not in slice 1" marks a design step that a later slice builds. The tables describing the direct actor below are historical. In the current channel path, `intake_turn/agy_recorded.rs` admits recorded ACP. Without that admission the turn is refused; no channel input, `DISPATCH:` included, runs the print CLI (#7651). Onboarding uses `provider_exec::execute_simple_with_timeout` independently.

| Transition | Code |
|---|---|
| `Arrive` | `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs` `execute_request` |
| `Boot` (path pick) | `src/bootstrap.rs:86` `agy_acp::install` → `src/services/agy_acp/mod.rs:43`; read in `execution_plan` of `stream_json_turn.rs` |
| `Boot` (open turn settled) | `src/services/discord/recovery_engine/restore_inflight.rs:120` `restore_inflight_states` (existing boot restore) |
| `Reload` | `src/config_live_reload.rs:146` `reload_from_path`; restart warning `:115`; row `src/config/reload_classes/table.rs` (`agy_acp`) |
| `PrintTurn` | `stream_json_turn.rs` `execute_request` (`agy::execute_routine` / `execute_streaming`) |
| `Spawn` | `src/services/agy_acp/mod.rs:110` `actor_for` → `actor.rs:229` `start` → `child.rs:53` `spawn`, record `child.rs:107` |
| `SweepOrphan` | `actor.rs:251` → `child.rs:133` `sweep_recorded` |
| `NewSession` | `actor.rs:353` (`session/new`), `:360` |
| `Reattach`, `ReattachRefused`, `LoadAnswered`, `ReplayOld` | Not in slice 1 (`session/resume`, `session/load`) |
| `SendPrompt` | `actor.rs:391` `prompt` (`session/prompt` `:415`) |
| `AgyResponds` | `actor.rs:372` → `turn.rs:151` `finish` |
| `SteerErrored`, `StreamTick` | Not in slice 1 (steering, slice 2b) |
| `AgyDies` | `actor.rs:208-212` (`Eof`/`Exited` → `lost`) |
| `WatchdogKill` | Historical slice 1 transition and coordinates. S3b maps its replacement below. |
| `ZombieResponse` | incarnation fence `actor.rs:181`, `:223` `owns` |
| `UserStop`, `SendCancel` | `src/services/discord/health/recovery/runtime_stop.rs:106` → `turn.rs:26` `drive` → `actor.rs:421` (`session/cancel` `:431`) |
| `ForceStop` | `runtime_stop.rs:104`, `turn_stop/judged_stop.rs:156`, `provider/cancel_token_cleanup/executor.rs:88` |
| `ForceIntent` | Mutant only (`ForceOrder = "cancel_first"`) |
| `SendTerminate` | `turn.rs:45`, `:62` → `actor.rs:192`, `:196` → `actor.rs:440` `stop_child` → `child.rs:31` |
| `ExitReported` | `actor.rs:181` → `child.rs:122` `forget` |
| `Clear`, `CloseAfterTurn` | Not in slice 1 (`/clear` handling; `per_turn` is the rejected alternative) |
| `Crash` | Process exit (no code) |
| `Settle` | `turn.rs:151` → spool `turn.rs:87` → turn_bridge |

## Recorded relay (S1b)

[`AgyAcpRelay.cfg`](AgyAcpRelay.cfg) checks `RelayAttachesOwnExecution`. The client attaches when its execution header matches the endpoint and is held when the endpoint serves another execution. This handshake only establishes the relay connection. When AgentDesk crashes, its connection drops and the relay can serve the next client after boot. Keeping these transitions in their own model avoids exploring every relay state alongside every turn state.

`launch_herdr_session_as` in `src/services/herdr_launch.rs` checks the canonical owner, identity kind and endpoint before launch and holds a Pending pane owned by a different execution nonce. `admit_recorded` in `src/services/session_host/create.rs` checks the planned server and command before calling the host. The pane starts AgentDesk's relay entry in `src/lib.rs`, and `RelayLaunch::attach` in `src/services/agy_acp/relay/launch.rs` uses the relay's execution header.

## Recorded turn presence (#8081)

`Written` represents a confirmed foreground write. Its tuple holds the destination, execution and turn. The second write either reuses the execution or starts a new one. `Publish` checks the complete tuple before a result changes the visible state. The model checks ownership of the observation. The relay tests cover the wire protocol and the lifetime of an automatic reply.

| Configuration | TLC result |
|---|---|
| [AgyAcpRelay.cfg](AgyAcpRelay.cfg) | All six invariants hold with `CurrentRelay`. |
| [AgyAcpStalePresence.cfg](AgyAcpStalePresence.cfg) | `StaleRelay` breaks only `OnlyCurrentTurnVisible`. After `Written(<<1,1,1>>)` and `Written(<<1,2,2>>)`, the first execution publishes `done` over the second execution's `working`. |

The scoped TLC run selected the six configurations of `AgyAcpRelay.tla`. All six matched [the expectations](../expected/agy-acp/AgyAcpRelay.tsv), including the three boot mutants and the cutover checks. The final step returned `STEP_RC=0`.

`PromptReader::prompt` supplies the confirmed foreground record. The supervisor maps completion, cancellation and failure to `done`, `idle` and `error`. An unrecognized stop reason gives no reading. `recover_custody` can find an already terminal prompt before attaching a controller. It publishes that snapshot only for the same execution and turn. An open prompt remains busy while the controller handles a matching `session/request_permission`. The transient `permission_pending` reason lasts only for the automatic reply. There is no structured evidence of a human question in this flow, so question detection is unsupported.

| Model transition | Code coordinate |
|---|---|
| Written | `src/services/agy_acp/relay/recorded_turn.rs:198,307` |
| Publish | `src/services/agy_acp/relay/recorded_turn.rs:225-248,1403-1421`; `src/services/tui_o/writer/agy_delivery/recovery.rs:181-184` |
| Display query | `src/services/agy_acp/relay/recorded_turn.rs:191-196`; `src/services/discord/turn_presence/supervisor.rs:180-216` |

`recorded_acp_presence_follows_only_the_current_destination` exercises both supervisor queries, the automatic reply, separate parent and thread destinations, a simultaneous transcript reading and a late terminal. `recovered_prompt_after_authority_change_forwards_mailbox_stop_and_denies_permission` exercises ownership loss and recovery. `resident_reconnect_sends_only_changed_system_once` replays a previous refusal after a new turn on the same execution.

## Boot keeps the recorded execution (S3a)

[`AgyAcpRelay.cfg`](AgyAcpRelay.cfg) still checks `NoOwnRowLost`, `NoOtherRowKept`, `NoFailedReceiptOnOwn` and `NoBootRerun`. The original boot model had 376 distinct states. The three mutants below still break the boot rules.

Since #8339 (ACP inflight decouple) a recorded ACP turn writes no inflight row, so boot has no recorded row to keep, mark or hand to the general restore. The discovery, kept verdict and restore filter that these rules described were removed. Boot now only validates the delivery records before the reaper (`scan_before_reap` in `src/services/tui_o/writer/agy_delivery/boot_recovery.rs`), and the settlement of a restarted turn is modelled in [Settlement from the delivery record](#settlement-from-the-delivery-record-8339).

| Mutant | Change | Breaks |
|---|---|---|
| [`AgyAcpBootReapFirst.cfg`](AgyAcpBootReapFirst.cfg) | the reaper runs before discovery | `NoOwnRowLost` |
| [`AgyAcpReceiptBeforeKeep.cfg`](AgyAcpReceiptBeforeKeep.cfg) | the owed-origin failed receipt is written before the kept check | `NoFailedReceiptOnOwn` |
| [`AgyAcpRestoreKept.cfg`](AgyAcpRestoreKept.cfg) | the general restore is handed the kept row | `NoBootRerun` |

## Model selection (S3)

Written against the S3 lane code on `a9e0f00ed8`. `ModelSpec` checks a turn's explicit model write (`session/set_config_option`) before its first prompt, with two inputs on one channel. Each child numbers its requests from 1, so a write's id alone repeats across children. A reply carries the id and the incarnation of the child that wrote it. agy answers each write once, with one of three replies, and the actor reads each reply line once:

- **applied**: `configOptions` names the requested model as `currentValue`. An exact listed value comes first, and a legacy ID matches only the longest listed family it extends with `-`. So `flash` never confirms `flash-lite`.
- **error**: the model is unchanged.
- **broken**: no `configOptions`, an empty array, or a `currentValue` that is not the requested model.

Replies may arrive at any later time, also after their child was stopped. The entry points and their code coordinates are in the table above `ModelInput` in [`AgyAcpSession.tla`](AgyAcpSession.tla).

| Rule | Meaning |
|---|---|
| `ModelConfirmedBeforePrompt` | A first prompt goes out only after the reply to that input's own write, from the child that received it, applied the requested model. |
| `ModelRefusalKeepsSession` | A model refused before any write, or an error reply, ends only that turn. The child stops only after a broken reply or a cancel while the write is unanswered. |
| `NoPromptAfterBrokenReply` | After a broken reply no later input is prompted on that child, so its cache of options cannot be reused. |
| `NoStaleModelReply` (witness) | Expected to break: an earlier child's reply with the id of the live child's pending write reaches the actor and is discarded. |

| Config | What it fixes | Distinct states | Broken |
|---|---|---:|---|
| ModelSelection | Pending writes keyed by (incarnation, id), each reply read once and dropped with its child; a reply confirms only its own write and only when it applied the model; error replies and local refusals keep the child, broken replies stop it | 489 | none |
| ModelNoFence | Mutant (`Fence = FALSE`): any applied reply confirms the pending write | 271 (stopped at the violation) | `ModelConfirmedBeforePrompt` |
| ModelStaleWitness | Write, cancel, new child, new write with the same id, then the first child's reply arrives | 167 (stopped at the violation) | `NoStaleModelReply` |

The ModelNoFence counterexample: on one child input 1's write is refused, input 2 writes, input 1's earlier applied reply confirms input 2 and its prompt goes out. The witness trace: `RequestModel` (child 1, id 1), `CancelModel`, `ModelSpawn`, `NewSession`, `RequestModel` (child 2, id 1), then the child 1 reply is discarded.

A local mutant was checked once and not committed, because it needs no constant. In it, `BrokenModel` refuses the turn like an error reply and keeps the child. It breaks `NoPromptAfterBrokenReply`: input 1 gets a broken reply, then input 2 is prompted on the same child.

The turn `Spec` keeps its fairness on `coreVars`, the variables it had before this section, so its liveness runs leave the model write state out. All 23 agy-acp configs passed `scripts/ci/statecharts_tlc.py --base origin/main --jobs 1 --timeout 300`, the CI per-config limit. The slowest were PerTurn (260 s), Design (174 s) and DesignLoad (145 s). PerTurn has the same 283,265 distinct states as on origin/main, and its safety run takes about the same time there (13 s against 11 s).

Rust tests in `src/services/agy_acp/lifecycle_tests.rs`: `acp_model_selection_precedes_prompt`, `a_model_reply_that_did_not_apply_the_model_sends_no_prompt` (unchanged, empty and `flash` for `flash-lite`), `a_broken_model_reply_leaves_no_cached_model_for_the_next_turn` (empty and missing `configOptions`), `a_refused_model_keeps_the_resident_session_for_the_next_turn`, `an_earlier_childs_model_reply_never_answers_the_next_childs_write`.

## Not covered

- Repeated failures are bounded to one each. Both kinds of steer failure share one budget.
- Signals reaching other process groups are not modelled. Group isolation is a slice 1 process test (design §16), not a model property. The model only fixes the order: no new spawn while an orphan of the old child may run.
- The two kinds of steer failure are one action. Their only difference is the notice wording (§6.4.1).
- The Unix sweep's hold branch (probe error: no spawn, failure notice) is a slice 1 process test, not modelled.
- The durable-row read in the receipt merge failing (receipt held, row marked) and the row belonging to another turn are slice 2b tests, not modelled.
- The write-ahead save of a steered input's origin failing is a slice 2b test. In that case the prompt is not written and the input goes to the queue unsent.
- The queue drop done by `/clear` is abstracted.
- Unsolicited output after a turn is dropped by design and not modelled.
- Steering of HTTP iMessage inputs is out of scope: they stay queued.
- Whether agy reflects a steer in its answer cannot be observed at the protocol level.

Raw TLC output is in the lane folder `hl-20260925/i8339/tlc1f/` and, for the forced-stop and record rules, `hl-20260925/i8339/s1-2/` and `s1-3/`; the path rule's in `s1-4-tlc/`. These are model results, not Rust test results.

## HTTP cancel after session expiry

`AgyAcpHttpCancel.cfg` checks the recorded relay path in `AgyAcpSession.tla`.
The fixed-session GC can disconnect a row while the relay still owns an open prompt.
The forwarding request carries the execution nonce and log ID. The owner reselects
the row, and the relay admits one cancel while the channel, owner, nonce and log
identity agree. The waiting input remains queued.

| Transition | Code coordinates |
|---|---|
| `HttpExpire` | `src/db/dispatched_sessions.rs` (pre-T3 line 1207) |
| `HttpForward` | `src/services/session_forwarding/acp_cancel.rs:34` and `src/services/session_forwarding/acp_cancel.rs:77` |
| `HttpOwnerMoves` | The receiver fence compares the advertised owner, current row owner and receiving node at `src/services/session_forwarding.rs:86`. |
| `HttpSocketReused` | The relay compares the destination, nonce, log ID and owner at `src/services/agy_acp/relay/cancel.rs:44`. |
| `HttpReceive` | `src/services/session_forwarding/acp_cancel.rs:70` checks the pinned execution. `src/services/agy_acp/relay/cancel.rs:51` checks the single cancel key, and the stdin pump writes the notification at `src/services/agy_acp/relay/mod.rs:319`. |

| Entry point | Path |
|---|---|
| Direct HTTP Cancel | `src/server/routes/queue_api.rs:210` → `src/services/queue.rs:364` → `src/services/session_forwarding/acp_cancel.rs:17` |
| HTTP forwarding | `src/services/session_forwarding/acp_cancel.rs:77` uses the trusted owner route and pins the nonce and log ID at `src/services/session_forwarding/acp_cancel.rs:88`. |
| Owner revalidation | `src/services/session_forwarding/acp_cancel.rs:34` locks and selects the row. `src/services/session_forwarding/acp_cancel.rs:70` checks the forwarded identity, then `src/services/agy_acp/relay/transport.rs:76` admits the request against live relay state. |
| Active HTTP Cancel and force | `src/services/queue.rs:375` enters the existing forwarder and `src/services/queue.rs:185` revalidates the selected owner. |
| Discord `!stop` | `src/services/discord/commands/text_commands.rs:99` → `src/services/discord/commands/text_commands/native_stop.rs:11` → `src/services/discord/commands/text_commands.rs:20`. The direct ACP driver sends its turn-scoped event at `src/services/agy_acp/turn.rs:48`, and `src/services/agy_acp/actor.rs:476` uses the same notification builder as the relay. |

The HTTP regression `http_cancel_reaches_disconnected_live_acp_pg` exercises the
owner route with a surviving relay, an expired PG row, and a queued input.

## Silent turns and explicit cancel (S3b)

The S3b code uses the S2 landing `6eac07cd1d` and the later HTTP cancel landing in
`b8176377aebc62c4922d3866f9db780bcac1af7d` as its base. The model SHA256 is
`f2c7754235b2110a18be09fc6ebbfe8e8eb2bf51ac1d20628048d74edf29c104`.
T3's `AntigravityAdapterV2` sets a 15-minute prompt inactivity timeout and delegates cancel
to the runtime. S3b removes the inactivity timer from the existing AgentDesk actor and keeps
its 15-second explicit cancel grace. [T3 adapter](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/orchestration-v2/Adapters/AntigravityAdapterV2.ts#L346-L371)

Provider silence can stutter with the prompt and its owner intact. `EveryInputSettles`
checks eventual settlement on runs that keep leaving the uncancelled provider wait.
`CancelSettles` requires settlement of each affected input after `SendCancel`, even if
a subsequent prompt waits forever. The weakly fair `CancelDeadline` represents the
expiry after the grace period. The model proves eventual settlement. The Rust cancel
test exercises the clock with a 300 ms grace and a 2 s bound. `NoForeignResponse`
covers a late answer after the cancelled child has been replaced.

| Config | Landed base | S3b |
|---|---|---|
| `AgyAcpDesign` | Pass, 197,984 distinct states | Pass, 126,790 distinct states |
| `AgyAcpNoWatchdog` | `EveryInputSettles` fails, 101,588 distinct states | `CancelSettles` fails, 101,588 distinct states |
| `AgyAcpNoFence` | `NoForeignResponse` fails | `NoForeignResponse` fails after cancel expiry and respawn |
| `AgyAcpModelSelection` | Pass, 489 distinct states | Pass, 489 distinct states |
| `AgyAcpHttpCancel` | Pass, 41 distinct states | Pass, 41 distinct states |

With the Design constants, the scratch witness `[]<> ~(running /\ proc = "up" /\ open # {} /\ ~cancelReq)`
held on the landed base. TLC found stuttering on a live, uncancelled prompt in S3b (exit 13).
The `NoWatchdog` counterexample also stutters, with `cancelSent = TRUE` and the cancelled
input still open. `NoFence` takes `SendCancel`, `CancelDeadline`, respawn, a new prompt
and `ZombieResponse` to violate the new turn's ownership.

The coordinates below apply to the direct actor. The previous sections describe the broader
design and the recorded relay's separate entry points.

| Model transition | Code coordinate |
|---|---|
| `Arrive` | `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs` `execute_request` |
| `Spawn`, `SweepOrphan` | `src/services/agy_acp/actor.rs:206`, `src/services/agy_acp/child.rs`, `src/services/agy_acp/child.rs` |
| `NewSession` | `src/services/agy_acp/actor.rs:344` |
| `Reattach`, `ReattachRefused`, `LoadAnswered`, `ReplayOld` | Design resume and load alternatives. The resume codec is at `src/services/agy_acp/protocol.rs:50`. |
| `SendPrompt` | `src/services/agy_acp/actor.rs:438` |
| Uncancelled prompt stutters | `src/services/agy_acp/actor.rs:139` blocks for the next event with the open turn retained. |
| `AgyResponds` | `src/services/agy_acp/actor.rs:281` matches the request. `src/services/agy_acp/actor.rs:393` finishes the prompt. |
| `SteerErrored`, `StreamTick` | Steering and origin refresh are design transitions. The direct actor rejects a second turn at `src/services/agy_acp/actor.rs:207`. |
| `AgyDies` | `src/services/agy_acp/child.rs`, `src/services/agy_acp/child.rs:17` → `src/services/agy_acp/actor.rs:186` → `src/services/agy_acp/actor.rs:150` |
| `UserStop`, `SendCancel` | `src/services/agy_acp/turn.rs:43` → `src/services/agy_acp/actor.rs:174` → `src/services/agy_acp/actor.rs:467` |
| `CancelDeadline` | `src/services/agy_acp/actor.rs:53`, `src/services/agy_acp/actor.rs:131`, `src/services/agy_acp/actor.rs:150` |
| `ZombieResponse` | `src/services/agy_acp/actor.rs:185` checks the incarnation, `src/services/agy_acp/actor.rs:281` pairs it with the request ID, and `src/services/agy_acp/actor.rs:493` clears the pending map when a child stops. |
| `ForceStop`, `SendTerminate` | `src/services/discord/health/recovery/runtime_stop.rs` → `src/services/agy_acp/turn.rs:46` and `src/services/agy_acp/turn.rs:63` → `src/services/agy_acp/actor.rs:175` → `src/services/agy_acp/child.rs:31` |
| `ForceIntent` | Model variant for a force intent published after the cancel. |
| `ExitReported` | `src/services/agy_acp/actor.rs:164` |
| `Clear`, `CloseAfterTurn` | Modelled session retirement and per-turn child lifetime alternatives. |
| `Settle` | `src/services/agy_acp/actor.rs:500` → `src/services/agy_acp/turn.rs:152` |
| `Crash`, `Boot`, `Reload` | Process exit, then `src/bootstrap.rs:76` and `src/services/discord/recovery_engine/restore_inflight.rs:111`. Reload enters at `src/config_live_reload.rs:148`. |
| `PrintTurn` | `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs` `execute_request` (`agy::execute_routine` / `execute_streaming`) |
| `Rest` | Model stutter after all inputs settle. |

| Entry point | Runtime path |
|---|---|
| Human Antigravity turn admitted to the direct ACP driver | `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs` `execute_request` → `src/services/agy_acp/mod.rs:78` → `src/services/agy_acp/turn.rs:27` → `src/services/agy_acp/actor.rs:173`. Eligibility is checked in `acp_eligible` of `stream_json_turn.rs`. |
| Child stdout and waiter | `src/services/agy_acp/child.rs` and `:100` → incarnation-gated line, EOF and exit handling at `src/services/agy_acp/actor.rs:164` and `:182`. |
| Person stop, teardown or force stop | `src/services/discord/commands/text_commands/native_stop.rs:11` or `src/services/discord/health/recovery/runtime_stop.rs:67` → cancel-token check at `src/services/agy_acp/turn.rs:43` → turn-scoped control at `src/services/agy_acp/actor.rs:174`. |
| Actor handle shutdown | `src/services/agy_acp/actor.rs:68` sends shutdown and `:142` exits the receive loop. |
| Recorded Herdr endpoint and forwarded HTTP cancel | `src/services/herdr_launch.rs:503` and `src/services/session_host/create.rs:219` admit the recorded execution. `src/services/agy_acp/relay/launch.rs:176` reattaches by header. The HTTP path above checks the same execution before sending cancel. |
| Automated review, routine and E2E | The foreground ACP gate `acp_eligible` in `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs` limits that path to human inputs. The existing print and routine branches are in `execute_request`. E-66 runs on the production test channel from `scripts/e2e/continuous/agy_driver.py`. |

Rust coverage lives in `src/services/agy_acp/lifecycle_tests.rs`.
`a_silent_acp_child_can_answer_its_open_prompt` (①, ⑤) holds the fixture reply for 3 s,
past the base's 2 s fixture deadline, and checks one prompt, one answer and the original
live child. The existing `a_person_stop_asks_agy_to_cancel_and_teardown_or_silence_ends_the_child`
covers an ignored cancel, a normal cancel acknowledgement and force teardown.
`a_reply_from_an_earlier_child_never_closes_the_current_turn` exercises the response fence.

## S2 native prompt outcome

[`AgyAcpNativePrompt.cfg`](AgyAcpNativePrompt.cfg) checks two serial inputs. They share a resident child after a reply. A cancel timeout retires the child, and the next input starts a fresh child whose first request can reuse the old request ID. The model records the transcript boundary at send. The final step can prove failure only when it follows the boundary, the launch and read are verified, the reply owns the pending prompt, and cancellation has not been requested.

| Model transition | Code coordinates and entry points |
|---|---|
| `NativeInit`, `Arrive` | Human ACP admission enters `execute_request` in `src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs`. `src/services/agy_acp/mod.rs:85` submits the turn through `src/services/agy_acp/turn.rs:27` and `src/services/agy_acp/actor.rs:174`. The destination actor initializes at `src/services/agy_acp/actor.rs:75`. |
| `NativeSpawn` | A turn without a resident session starts the child at `src/services/agy_acp/actor.rs:207`. `src/services/agy_acp/child.rs` captures the transcript profile after the final child environment is applied. Profile resolution is at `src/services/agy_acp/child.rs:28`. |
| `CreateSession` | Initialize and `session/new` replies reach `src/services/agy_acp/actor.rs:328` and `src/services/agy_acp/actor.rs:352`. |
| `NativeSend` | No model write takes `src/services/agy_acp/actor.rs:434`. An applied model reply takes `src/services/agy_acp/actor.rs:384`. Both capture a baseline at `src/services/agy_acp/actor.rs:462` via `src/services/agy_acp/turn_outcome.rs:429`, then register the pending request before writing at `src/services/agy_acp/actor.rs:256`. |
| `NativeErrorStep` | The child appends the SQLite step. The read boundary is the `idx > baseline` query at `src/services/agy_acp/turn_outcome.rs:397`. |
| `NativeResponse`, discarded reply | The stdout reader at `src/services/agy_acp/child.rs` tags each line with its incarnation. `src/services/agy_acp/actor.rs:183` fences the child and `src/services/agy_acp/actor.rs:282` removes the matching request once. Replies from another child or for a missing request leave the turn open. |
| `NativeResponse`, matched reply | `src/services/agy_acp/actor.rs:394` handles the matching prompt reply. `src/services/agy_acp/actor.rs:514` checks the step through `src/services/agy_acp/turn_outcome.rs:467` and classifies it at `src/services/agy_acp/turn_outcome.rs:334`. A missing proof or unreadable log leaves the typed stop reason in force. |
| `UserStop`, `SendCancel` | Stop intent reaches the token read at `src/services/agy_acp/turn.rs:43` and the actor notification at `src/services/agy_acp/actor.rs:473`. `src/services/agy_acp/turn.rs:153` gives that token priority at terminal output, including when the provider reply arrives before the actor sees the cancel. |
| `CancelDeadline` | `src/services/agy_acp/actor.rs:132` detects expiry and `src/services/agy_acp/actor.rs:151` ends the child and settles the turn. |
| `Settle` | `src/services/agy_acp/actor.rs:506` takes the open turn once. `src/services/agy_acp/turn.rs:167` routes native errors to the single failure record and `StreamMessage::Error` at `src/services/agy_acp/turn.rs:141`. The existing success path emits `Done` at `src/services/agy_acp/turn.rs:191`. |

| TLC run on `AgyAcpNativePrompt.cfg` | Result |
|---|---|
| Before, reply uses the former typed `end_turn` mapping | rc 12, `NativeResponseSettles` violated at depth 7. A verified current error produced `answer`. |
| After, reply uses the current step when verified | rc 0, 2,439 distinct states and depth 18. Safety and both settling properties passed. |

The Rust regression `only_the_current_acp_prompt_error_step_fails_its_turn` (①, ⑤) checks the failure record and one stream error for the first prompt, followed by a normal `Done` and success record on the same child with the earlier error still in its transcript.

### Recorded handoff, live activity, and idle retirement

| Action | Runtime boundary |
|---|---|
| `LegacyPost` / `Prepare` | `discord/router/message_handler/intake_turn.rs` transfers only an opted-in, original foreground human Discord turn before the bridge can start. `intake_turn/agy_recorded.rs::Candidate::prepare` is called from `intake_turn.rs::TurnStart::launch` for Discord and headless starts alike and requires the selected scope, settled legacy output, current gateway epoch, canonical PG placement and matching create witness. The saved marker rules out a later legacy bridge even if no relay exists yet. |
| `Reserve` / `PromptHandoff` / `ProviderWrote` | `tui_o/writer/agy_delivery/producer.rs::produce_recorded` reserves the original in `agy-delivery` before the physical launch. `agy_acp/relay/recorded_turn.rs::prompt_recorded` binds the raw selector and crosses into possibly sent immediately before the first authorized poll of relay prompt acceptance, not when the acknowledgement comes back. |
| `Bind` | `producer.rs::launch_bound` verifies the approved nonce, pane and source before `bind_pg` compares the Pending row and commits Bound under the ownership gate. Prompt handoff requires a fresh read of that Bound execution. |
| `Launch` / `Fail` / `Observe` | A failed bind leaves the hosted nonce Pending across boot. A live process or uncertain observation holds the channel. An empty location alone cannot prove absence. |
| `RetirePending` / `NextLaunch` | Once absence is proven, a fair cleanup attempt releases the exact Pending row. A fair next request can launch after the unsent plan is staged. This release is independent of idle journal retirement. |
| `SetupFailed` / `ExactTerminal` / `ReapAndSeal` | A proven pre-handoff failure seals the failure plan without a provider record; never promote a lost accept acknowledgement to unsent. `agy_acp/relay/recorded_output.rs::recorded_prompt` requires the exact prompt and confirmed write for success. A durable seal without a response, or an exit plus verified relay disappearance, closes the exact admitted prompt as failed rather than retrying it. An exit in a still-draining stream is not an end. `relay/mod.rs::record_exit` writes `Seal` only when the owned process group is gone; a group that outlives its kill by ten seconds leaves the log unsealed. |
| `UnsettledRetry` / `ReenterUnsent` | Every failure before prompt handoff reaches `intake_turn/agy_recorded.rs::Handoff::run`'s single `unsent` exit, which ends typing, releases the mailbox and returns the input. When boot recovery already completed an unsent failure for the same input, `store/agy_delivery.rs::State::unsent_failure` lets one new reservation replace it. `Candidate::prepare` consumes an input whose journal is completed after a send or cleared, so neither runs again. The check before a reused relay has three results (`recorded_turn.rs::Scan::condition`): quiet, hand-over or blocked. Requests left unanswered by an earlier turn are a hand-over, so they no longer refuse the input. `settle` answers each once and waits three seconds, then sends one `session/cancel` and waits three more. If the relay is still not quiet, nothing is sent and the input stays at the front. |
| `ControllerLost` / `Reattach` / `AskPermission` / `ReplyPermission` | `agy_delivery/recovery.rs::recover_custody` holds the turn's journal while reconnecting a verified live execution. `agy_acp/relay/recorded_turn.rs::recover_prompt` only acquires a vacant controller seat, replays unanswered request causes from the verified attachment barrier, keeps the original session and cancellation permission policy, and never resends the prompt. A controller disconnected during `After` releases its seat even when the provider is parked on permission. A request that arrives with no prompt open is answered by the watcher or by the next input, under one action key; see [autonomous custody](agy-acp-autonomous-custody.report.md). |
| `StopPrompt` / `ForcePrompt` | `agy_acp/relay/recorded_turn.rs::watch_cancel` observes the existing token while the controller awaits a frontier. The private relay checks the same header and live prompt at the original controller epoch. Force starts the existing child termination path after the cancel's write result or the existing stop-poll interval; a stop request alone is not a terminal proof. After a dcserver restart the turn has no mailbox, so `recorded_turn.rs::reattach_prompt` puts a new token on the recovered seat and drives the prompt through `drive_with_cancel`. `o_writer_io/agy/recovery.rs` cancels through that token and asks the relay only when no seat is registered, so one prompt gets one cancel and the relay's 15-second deadline still applies. The cancel `settle` sends for an earlier turn does not mark the next one. |
| `PrepareCard` / `SendCard` / `ConfirmCard` | `tui_o/writer/agy_delivery/live.rs::LiveReplay::advance` records an immutable handoff before Discord POST/edit. Unknown is reconciled against exact evidence, never automatically resent. |
| `Seal` / `Complete` | `LiveReplay::seal` freezes the first footer and terminal body. The full body plan precedes the footer, then `Replay::advance` projects PG idle and inflight clear, releases the mailbox, and wakes the next input only after delivery evidence. A held plan does not report completion. |
| `Boot` / `CustodyChecked` | `tui_o/writer/agy_delivery/boot_recovery.rs::recover_pending` discovers the bound source and verifies its owner again before recovery. Already sealed unsent failures can resume their checked local canonical-channel projection even if the relay never became bound. Neither path relaxes the legacy publication fence. |
| `SixHoursQuiet` / `Retire` | `session_idle_cleanup.rs::retire_idle_agy` (the channel transition lock and PG row CAS) and `agy_acp/relay/idle.rs::State::retire_idle` require no outstanding work and the matching quiet prefix. The existing selector, source, journal and queue stay durable. |

The Pending extension passed all three scoped TLC checks. The base configuration satisfied `NoDuplicateLaunch`, `PendingReleased` and `NextTurnAllowed`. DualPublish broke only `ExclusivePublisher` and RetryUnknown broke only `OneCardPost`, as expected.

Before the Pending extension, TLC explored 1,809 distinct states without error. The existing dual-publish and retry-unknown mutations still violated `ExclusivePublisher` (6 distinct states) and `OneCardPost` (211). An isolated mutation that relabels a written prompt as unsent violated `UnsentNeverDispatched` (27). A reachability check with the permission requested before boot found the expected Boot → CustodyChecked → Reattach → ReplyPermission path (361 distinct states). A force request after the provider's closing answer, before the controller releases its seat, was reachable (64 distinct states). These checks model evidence and custody; they do not execute a provider or Rust test.

## Recorded cutover S5

The configurations `AgyAcpCutoverSession.cfg`, `AgyAcpCutoverRelay.cfg`, and
`AgyAcpCutoverQueueCompletion.cfg` verify the recorded path, separately from the
historical direct-child design above.

| Configuration | Distinct states | Verified boundary |
|---|---:|---|
| `AgyAcpCutoverSession.cfg` | 11 | A's response does not close unresolved B; refused B is covered by the same terminal with a notice. |
| `AgyAcpCutoverRelay.cfg` | 12 | Planned detach preserves the recorded row and relay; a new Barrier resolves the old attempt once even with new admission disabled. |
| `AgyAcpCutoverQueueCompletion.cfg` | 16 | Waiting removal and joining B are mutually exclusive; replay keeps B's membership until the episode receipt. |

TLC 1.7.4 checked these three configurations without errors. These checks are
model evidence, not Rust or production runs.

The Discord offer enters `src/services/discord/router/intake_gate/busy_inject/acp_steer.rs`
before the native pane gate. `src/services/agy_acp/actor/recorded_steering.rs`
serializes live closure with its offer. `src/services/agy_acp/steering.rs`
persists B before any relay write under the same channel fence used by
`src/services/queue/cancel_effects.rs` for waiting receipts. The bounded relay
operation in `src/services/agy_acp/relay/steering.rs` checks the foreground
episode and exact epoch; an ambiguous ACK freezes that epoch and inspects the
verified prefix, never resending B. The delivery receipt names B only after
the recorded terminal has confirmed its Discord output; it then releases
the durable membership. `src/services/discord/recovery_engine/restart_notice.rs`
leaves these recorded turns to boot custody instead of settling them as a
pathless print interruption.


### Recorded relay failure boundaries

| Transition | Required evidence |
|---|---|
| `SpawnRejected` | The authenticated header exists and the definitive pre-spawn failure is sealed. A header alone is not terminal evidence. |
| `StartupFailed` | The first setup request starts one 90-second deadline through model selection and binding. Before prompt acceptance, timeout or controller loss retires the relay, including after a fresh selector was returned. A rejected selector cannot be reused. |
| `ResumeRejected` / `FreshSession` | A definitive refusal for the same resume request permits one fresh selection. Its context-loss notice belongs to the accepted turn's O plan. An ambiguous response never authorizes fallback. |
| `EofOrExit` / `ReapAndSeal` | EOF and leader exit use the same owned-child teardown. Relay exit evidence follows group cleanup and the final stdout drain; `Seal` also needs the process group gone. O alone completes delivery. |
| `StopPrompt` / `ExpireCancel` | The original durable soft-cancel acceptance starts a 15-second deadline. Controller replacement does not move it. Only the matching terminal disarms it. |
| `BootObservedUnsent` / `BootPendingInherit` | Boot checks the same Pending execution, durable source and O reservation. An unplaced launch requires its binding context, 60 seconds of quiet, an authorized server witness and a pane census. A placed launch requires proof that its root ended. Live, ambiguous or admitted input stays held. |

The updated recorded-preparation model treats each real-time deadline as an abstract transition. Once boot verifies that the execution ended, a later launch failure cannot replace that evidence with an unknown observation. With the three-way precheck, TLC 1.7.4 checked 79,387 distinct states with the base configuration and found no errors. `LeakCancel` lets the cancel sent for an earlier turn mark the next one and breaks only `NoPrematureControl`. Autonomous output has its own model, [AgyAcpAutonomousCustody](agy-acp-autonomous-custody.report.md).

### Queue completion with a waiting successor (#8339, c3)

In [AgyAcpQueueCompletion](AgyAcpQueueCompletion.tla), a recorded execution
cannot admit the next input until its predecessor is complete. The old judge
could see a waiting input every time: `ScheduleWake → JudgeHead (held) →
RetryWake → PersistHandoff → RefuseUnsettled` returns to the same state.
A scheduled wake and an attempted kickoff are not durable receipts.

| Queue policy | TLC 2.19 result | Evidence |
|---|---|---|
| [Before](AgyAcpQueueCompletionBefore.cfg) | RED, exit 13, 150 distinct states | `QueueWakeProgress` fails even with readable, aligned heads and no restart. |
| [Skip the check](AgyAcpQueueCompletionSkip.cfg) | RED, exit 12, 53 distinct states before stop | `CompleteNeedsQueueEvidence` fails: the journal reaches Complete without a verdict. |
| [Verify custody](AgyAcpQueueCompletion.cfg) | GREEN, exit 0, 150 distinct states | All three invariants and `QueueWakeProgress` hold, including acceptance of the waiting input. |
| [Utility restart without actor read](AgyAcpQueueCompletionUtilityRestartBefore.cfg) | RED, exit 13, 48 distinct states | `QueueWakeProgress` fails: 97 generated, queue exhausted. |
| [Utility restart with actor read](AgyAcpQueueCompletionUtilityRestart.cfg) | GREEN, exit 0, 56 distinct states | All three invariants and `QueueWakeProgress` hold: 123 generated, queue exhausted. |
| [Cutover](AgyAcpCutoverQueueCompletion.cfg) | GREEN, exit 0, 24 distinct states | Drop and recorded membership remain exclusive. |

`aligned` represents the actor mailbox and checked storage agreeing. With
neither a reservation nor a marker, `judge_head` accepts a waiting head as
`DurableHandoff` only when the trusted queue and actor have the same primary,
ordered source generations and canonical payload. A one-sided head,
unresolved injection or disagreement stays held. The verdict neither
dequeues the input nor claims its execution. Only the existing dispatch
path takes the head, writes the marker and starts the successor.

Both Utility configurations allow crashes only while the predecessor's
journal is `QueueDue`. They start with a waiting successor already known to
the actor. A crash drops volatile agreement, reservation and wake, not the
stored head. In the RED trace, ReopenAtStage → ScheduleWake → PersistHandoff →
Crash → Stabilize → Boot → ReopenAtStage → ScheduleWake leaves disk readable
but the mailbox unaligned. JudgeHead returns Held, and RetryWake →
ScheduleWake repeats without a reservation or journal completion.

A targeted replay restricting crashes to a still unreserved waiting head
also reproduced the review sequence: Crash → Boot → Stabilize → ReopenAtStage
→ ScheduleWake → JudgeHead (Held) → RetryWake. With the same property and
invariants, TLC found the loop before the change (exit 13, 72 generated / 36
distinct), but no violation after the actor read (exit 0, 60 / 30).

In GREEN, the Utility ScheduleWake reads the stored queue into the actor
before judging. Utility boot has no independent restore action or fairness
assumption for one. The general configurations still model normal providers
with a boot-time queue restore; Backstop itself never reads or aligns the
queue. Readable storage and matching heads remain required. The model assumes
storage eventually stabilizes and the existing wake, retry and dispatch paths
run fairly.

A separate crash after the journal reaches `Complete` is outside the Utility
GREEN claim. A scratch model allowing that crash reached Complete → Crash →
Stabilize → Boot → Backstop and then stalled on the waiting head (TLC exit 13,
`QueueWakeProgress`, 152 generated / 72 distinct). The scoped checker matched
all six committed-model configurations. These are model checks, not a live
ACP run.

## Planned restart while a recorded turn is starting (#8339)

A recorded turn has no inflight row, and its journal cannot rerun an input that never reached the provider. Before this change the planned restart waited only for claimed intake ticks. A Discord input whose agy launch was still preparing was therefore absent from the saved queue, and boot sealed it as failed without running it (test instance, 2026-12-24). [`AgyAcpRestartDrain.tla`](AgyAcpRestartDrain.tla) follows that one input across the restart.

| Config | TLC 1.7.4 result | Evidence |
|---|---|---|
| [Start counted](AgyAcpRestartDrain.cfg) | GREEN, exit 0, 63 generated / 50 distinct | `RunsAtMostOnce`, `InputKept`, `InputRuns` and `RestartCompletes` hold. |
| [Start not counted](AgyAcpRestartDrainUncounted.cfg) | RED, exit 12 | `InputKept` and `InputRuns` fail: the queue is saved while the input is still preparing, so boot has nothing to run. |

| Transition | Code |
|---|---|
| `Start` | `intake_turn/agy_recorded.rs::candidate` takes a `RestartHold` before it checks the channel. |
| `PromptHandoff` | `producer.rs::Writer::on_handed_off` runs the callback from `Handoff::run`, which releases the hold. From here the journal and relay carry the turn. |
| `ReturnUnsent` | A failed `Candidate::prepare` on the Discord path and `Handoff::run`'s `unsent` exit return the input before the last hold drops. A failed HTTP preparation answers 409 instead, so the caller still owns that input. |
| `Fence` / `DrainAndSave` | `deferred_restart.rs::prepare_deferred_restart` waits on `IntakeWorkerLifecycle::wait_until_drained`, then `mailbox_restart_drain_all` saves the queue. |
| `QueueWhileDraining` | `router/intake_gate.rs` queues new input once `restart_pending` is set. |
| `Exit` / `Boot` | `runtime_bootstrap/spawns.rs` exits after publishing the receipt. Boot starts the saved input. |

The model covers a planned restart only. A crash, SIGKILL or SIGTERM during preparation does not wait for the hold. Boot then reports the unsent input as failed and does not rerun it.

## Settlement from the delivery record (#8339, #9802)

[`AgyAcpJournalSettle.tla`](AgyAcpJournalSettle.tla) follows one recorded turn K from reservation through at most one crash. The version-5 delivery record owns K. Its execution nonce identifies the relay, the input list records consumed origins, and the durable attempt identifies a POST with no receipt yet. Normal settlement goes through `Footer → Settle → Release → Queue → Complete`. It still requires a footer receipt and settles the session with the original input set. The old disk label `Inflight` denotes `Settle`; there is no dependency on an inflight row.

After the footer, the recorded writer’s Replay holds the journal lock through Settle, Release and Queue. At Settle, receipt_committed starts a reaction task that can hold the message lock across Discord requests. Release used to wait for that same lock in note_released after mailbox release. It now schedules the view cleanup independently so Queue and Complete can proceed while Discord is slow. Clear still waits up to 200 ms for a journal release notification, rechecks the record and reports incomplete cleanup if the writer remains busy. The regression slow_reactions_do_not_block_three_agy_clears_pg covers this overlap and delivery of the first fresh reply.

An explicit clear can close the record after confirmed retirement of the same execution or after ruling out an execution. On boot, an unsealed record may close if its execution is retired, absent, legacy without any active turn, or superseded by a different nonce. A same-execution Bound or Pending row, in-flight launch, unknown owner, failed lookup, or live mailbox blocks orphan close. Closing atomically sets `Cleared`, removes attempts and unposted cards, and keeps posted receipts and the execution nonce. `Cleared` never replays body, cards, or footer. Discord delivery becomes terminal at the durable close; the same execution’s stale PostgreSQL turn marker can still remain. The model permits a crash after that close, including between reading the retired row and applying its compare-and-swap. Clear and boot both retry the projection from the durable record. `ClearedProjectionFenced` prevents projection onto an unknown row, a successor execution, or the same retired execution with a different turn nonce. `EventuallyReconciled` assumes fair retries when the exact retired marker remains readable and eligible. A changed or ambiguous row no longer qualifies and is left untouched. `EventuallySettled` assumes evidence for an unsealed journal eventually resolves; it does not require unresolved production ownership to unblock.

| Config | TLC 2.19 result | Evidence |
|---|---|---|
| [Before: no orphan close](AgyAcpJournalSettleBefore.cfg) | RED, exit 13, 675 generated / 480 distinct | `EventuallySettled` fails: `Crash → Boot → Stuttering` with no row, no live mailbox, an unsealed journal, and no launch in flight. |
| [Without a durable attempt](AgyAcpJournalSettleNoAttempt.cfg) | RED, exit 12, 503 generated / 339 distinct before stop | `NoDuplicatePost` fails: losing the attempt between POST and receipt lets recovery POST a second time. |
| [Delivery record and orphan close](AgyAcpJournalSettle.cfg) | GREEN, exit 0, 690 generated / 480 distinct | `TypeOK`, `NoDuplicatePost`, `ClearedNeverReposts`, `TerminalIsSettled`, `ClearedProjectionFenced`, `EventuallySettled`, and `EventuallyReconciled` hold. |

The scoped checker matched all three expectations (`STEP_RC=0`). The existing recorded-preparation model still covers fencing and unconfirmed POST custody. These are model checks, not a live ACP run.

| Transition | Code |
|---|---|
| `CaptureCard`, `PostCard`, `LiveSeal` | `src/services/tui_o/writer/agy_delivery/live.rs:113` `capture`, `src/services/tui_o/writer/agy_delivery/live.rs:424` `advance`, and `src/services/tui_o/writer/agy_delivery/live.rs:227` `seal`. |
| `Prepare`, `RepostUnrecorded`, `HandOffAndPost`, `ConfirmFromHistory` | `src/services/tui_o/writer/agy_delivery/mod.rs:365` `Replay::deliver`, `src/services/tui_o/writer/agy_delivery/mod.rs:504` `confirm_piece`. The model's repost exists only when the attempt is lost in the mutant; a production handed-off attempt is held. |
| `RecoverUnsealed`, `ResolveBootEvidence` | `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:259` `recover_custody`, `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:563` `finish_unbound`; `src/services/discord/inflight/removal/boot_reaper/recorded_recovery.rs:80` `observe_turn` rechecks the journal and mailbox. |
| `ClearOpen`, `CloseJournal` | `src/services/discord/commands/control/clear_teardown.rs:206` `close_agy_journal` from retired/absent clear paths and `src/services/discord/commands/control/herdr_recovery.rs:148` from recovered retirement. `src/services/tui_o/writer/agy_delivery/recovery.rs:255` and `src/services/tui_o/writer/agy_delivery/recovery.rs:299` check epoch and execution; `src/services/tui_o/store/agy_delivery.rs:527` `close_cleared` saves the terminal record. |
| `BootCloseOrphan` | `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:313` scans journal channels; `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:394` `close_orphaned` locks and rechecks the current execution row, launch and mailbox before closing the old record. |
| `ReadRetiredProjection`, `ReplaceProjectionRow`, `ReconcileCleared` | `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:481` re-reads the durable journal and projects only the exact local retired execution and turn by SQL compare-and-swap. It is called after the durable clear in `src/services/discord/commands/control/clear_teardown.rs:253` and in the journal-channel scan at `src/services/tui_o/writer/agy_delivery/boot_recovery.rs:330`. |
| `SettleSession`, `ReleaseLease`, `WakeQueue` | `src/services/tui_o/writer/agy_delivery/mod.rs:309` settlement, `src/services/tui_o/writer/agy_delivery/mod.rs:343` lease release, `src/services/tui_o/writer/agy_delivery/mod.rs:350` queue wake; `src/services/discord/outbound/o_writer_io/agy.rs:309` `confirm_delivery`, `src/services/discord/outbound/o_writer_io/agy.rs:490` `wake_queue`. |
| `Crash`, `Boot` | Process exit and `src/services/discord/inflight/removal/boot_reaper/recorded_recovery.rs:7` `recover_pending` (boot and periodic). |

<!-- doc-path-refs: removed src/services/agy_acp/actor.rs src/services/agy_acp/turn.rs -->
