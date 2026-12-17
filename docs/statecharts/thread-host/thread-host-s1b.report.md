<!-- doc-path-refs: removed src/services/discord/router/herdr_consent/admission.rs src/services/discord/turn_presence/activity/unbound/completed_scheduled.rs -->
<!-- doc-path-refs: removed src/services/discord/router/herdr_consent/admission.rs -->
<!-- doc-path-refs: removed src/dispatch/dispatch_context.rs src/services/auto_queue/runtime.rs -->
# Thread host decision consumers, S1b (#8118)

Model `ThreadHostS1b.tla`, written against `2668bdeefd` (S1a head) plus the S1b change.
It covers what S1b changes: which host a command, a cleanup or an input consent acts on, and what a thread's recorded execution keeps after a refused turn.
It also models two things the S1a model did not separate (S1a review P2-1): what each synchronous reader *does* on `Unknown`, and the restart/restore boundary of the record.
Placement, launch, the first input and Herdr fresh threads are S2 and are not modelled.

## Modes

- `S1bFirst`: the first S1b head `9e28c137ae`. The key holders A2/A6/A9 derived a token from the key (`token_hash_of`), and A9 read provider and key only from the slot's `thread_channel_id` row.
- `Before`: the S1a head. A1-A9, `#24` and the consent check read the channel's own boot entry; a refused turn forgets the record.
- `Rev4`: design delta 4 taken literally. One `Option<String>` read from the process record by channel only; a thread's input always asks its parent's consent.
- `After`: the S1b code (`session_host/host_decision.rs`, `turn_host.rs` `recorded_execution`).
- `S2Seed`: the restore contract the activation slice must meet: boot restore seeds the record of a Bound thread and readers wait for it.
- `Mut*`: `After` (or `S2Seed` for `MutSeedLate`) with one rule removed.

## Entries and transitions

| Entry | Meaning |
|---|---|
| `BootHerdr` | Channel with its own boot Herdr entry |
| `BootTmux` | Channel no boot entry names |
| `LiveTmux` | Thread under a Herdr parent, legacy row, tmux Present |
| `DeadTmux` | Thread under a Herdr parent, legacy row, tmux Missing |
| `ProbeFail` | Thread under a Herdr parent, legacy row, tmux probe failed |
| `HerdrBound` | Thread under a Herdr parent, Bound row at the parent's endpoint (no production path before S2) |
| `Unresolved` | Thread whose parent the boot view holds unresolved |
| `SlotGc` | Slot thread under a Herdr parent whose `sessions` rows `thread_gc` deleted (`db/dispatched_sessions/thread_gc.rs`); `thread_id_map` still names it |
| `LegacyKey` | Thread under a Herdr parent, live tmux, a legacy `host:tmux` key that `SessionIdentity::parse` reads with no token (`domain/session_identity.rs:59-64`) |

`SlotGc` and `LegacyKey` come from the key holders in the entry table: A2 `session_resume.rs:408`, A6 `inflight/host_recovery_guard.rs:105`, A9 `auto_queue/runtime.rs:487`. At `9e28c137ae` the `token_hash_of` callers were `session_resume.rs:406`, `host_recovery_guard.rs:104` and `auto_queue/runtime.rs:552`.

| Transition | Code |
|---|---|
| `CmdRestart` | `discord/commands/restart.rs` `restart_channel` (A1, matches all three decisions) |
| `CmdTmuxOp` (key holders) | `S1bFirst`: `auto_queue/runtime.rs:552` gave `token_hash_of(None)`, then `host_decision.rs:119` `ProviderUnknown` (SlotGc); a legacy key gave no token, then `host_decision.rs:152` "no database or token" (LegacyKey). After: `host_decision.rs:105-117` reads every row of the thread, and none at all means `:203` Nothing, so Tmux; `:86` uses the key in hand, `:250` finds the row by key, and the tmux probe gives Tmux. The slot binding is released at `auto_queue/runtime.rs:380` |
| `CmdTmuxOp` | A2 `session_resume.rs`, A3/A4 `admin_host_guard.rs`, A5 `session_locator.rs`, A6 `inflight/host_recovery_guard.rs`, A7 `session_idle_cleanup.rs`, A8 `tmux_watcher/host_gate.rs`, A9 `auto_queue/runtime.rs`: `HostDecision::tmux_refusal` |
| `CmdRelaunch` | `commands/config/provider_settings.rs` `claude_local_tui_relaunch_applies` via R1-R4 |
| `Input` | `router/herdr_consent/admission.rs` `check` (W2) |
| `Turn` | `turn_host.rs` `for_turn` → `recorded_execution` → `thread_host::record_judged` |
| `Restart` | `thread_host.rs` `JUDGED` is process memory |
| `BootRestore` | S2 contract only (`recovery_engine/herdr_reader.rs` Bound restore) |
| `SyncRead` | S1a readers `#15` `turn_mode_tmux`, `#43` `nameless_gate`, `#45` `defer_owned_busy_view`, as behaviour: recorded Herdr takes the Herdr path, anything else keeps the tmux path |

## Rules

| Rule | Meaning |
|---|---|
| `UnknownRunsNoHost` | An undecided execution starts no host, changes no tmux session and takes no relaunch |
| `TmuxThreadNoHerdrOp` | A tmux thread is never restarted on Herdr |
| `TmuxThreadTmuxOpsAdmitted` | A tmux thread's tmux operations are not refused |
| `LiveTmuxRelaunchApplies` | A live tmux thread takes its relaunch, right after a restart included |
| `HerdrNoTmuxOp` | A Herdr execution is never restarted or changed as tmux |
| `BootUnchanged` | Own-boot and plain channels act as before |
| `TmuxInputNotConsentHeld` | A tmux thread's input never waits on its parent's consent |
| `HerdrInputUnderConsent` | A Herdr thread's input is asked under its parent's consent |
| `S1bChildInputKeepsMain` | Before activation, every thread input's consent result is the S1a head's |
| `TmuxThreadKeepsTmuxPath` | P2-1: a live tmux thread's synchronous readers keep the tmux path on `Unknown` |
| `RefusalKeepsLivePane` | P2-4: only a restart before the next turn may leave a live Herdr pane read as tmux |
| `SlotRotationProceeds` | P1-1: a GC'd slot thread and a legacy-keyed thread reach the row checks; the slot binding is not refused forever |
| `RestoredBeforeRead` | P2-1: a live Herdr pane is never read as tmux, a restart included (needs the S2 seed) |
| `CommandsAnswer` | Every command and the input are answered (liveness) |

## Results

| cfg | expected | result |
|---|---|---|
| `BeforeAll` | RED | `HerdrInputUnderConsent`, `HerdrNoTmuxOp`, `RefusalKeepsLivePane`, `RestoredBeforeRead`, `UnknownRunsNoHost` |
| `BeforeS1b` (no `HerdrBound`) | RED, intended change only | `UnknownRunsNoHost` |
| `BeforeNoProbe` | GREEN (control) | GREEN: without undecided threads S1b equals the S1a head |
| `S1bFirstAll` | RED (reviewed head) | `SlotRotationProceeds`, plus the known gap `RestoredBeforeRead` |
| `MutRowlessHold` | RED | `SlotRotationProceeds` (rows read, none: `ProviderUnknown` again) |
| `MutKeyDropped` | RED | `SlotRotationProceeds` (key ignored, token derived from it) |
| `Rev4All` | RED | `LiveTmuxRelaunchApplies`, `RestoredBeforeRead`, `S1bChildInputKeepsMain`, `SlotRotationProceeds`, `TmuxInputNotConsentHeld`, `TmuxThreadNoHerdrOp`, `TmuxThreadTmuxOpsAdmitted`, `UnknownRunsNoHost` |
| `Rev4S1b` | RED | the same less `RestoredBeforeRead` |

`SlotGc` and `LegacyKey` are in every cfg's entries; `Before`, `After`, `S2Seed` and the older mutants answer them as before (GREEN on `SlotRotationProceeds`).
| `AfterS1b` | GREEN | GREEN |
| `AfterAll` | RED, known gap | `RestoredBeforeRead` only |
| `S2SeedAll` | GREEN (S2 contract) | GREEN |
| `MutSeedLate` | RED | `RestoredBeforeRead` (seed present, readers not gated on it) |
| `MutRestartSome` | RED | `UnknownRunsNoHost` |
| `MutCacheOnly` | RED | `HerdrInputUnderConsent`, `LiveTmuxRelaunchApplies`, `TmuxThreadTmuxOpsAdmitted`, `UnknownRunsNoHost` |
| `MutConsentAlways` | RED | `S1bChildInputKeepsMain`, `TmuxInputNotConsentHeld` |
| `MutConsentSkip` | RED | `HerdrInputUnderConsent` |
| `MutNoStageGate` | RED | `S1bChildInputKeepsMain`, `TmuxInputNotConsentHeld`, `TmuxThreadNoHerdrOp`, `TmuxThreadTmuxOpsAdmitted` |
| `MutRefusedForgets` | RED | `RefusalKeepsLivePane` |
| `MutUnknownSkipsTmux` | RED | `TmuxThreadKeepsTmuxPath` |

Mutant cfgs leave `RestoredBeforeRead` out (it is the known gap of every non-seeded mode) so each RED belongs to its own mutant; `MutSeedLate` keeps it.

## Outside the model

- Downstream row checks (`keyed_teardown`, `slot_thread_host_refusal`, `resume_host_refusal`): `Done` means only that the tmux path was entered.
- Codex threads, selectors and Herdr fresh threads (S2 `next_host`), the consent card lifecycle (S2 P1-C).
- Each consumer's code beyond its decision is covered by unit tests, not by this model.

## S2 placement section (`SpecS2`)

Written against main `b04ea56650e5397989d33f1be199be21a83c8d0e` (S1a and S1b landed) for the S2 design prep (`docs/design/i8118/s2-prep.md`).
`SpecS2` is a separate specification in the same module; the S1 `Spec` keeps the new variables constant, and every S1 config above gives the same result as before.
It models where a thread's new execution under a Herdr parent runs, and what restart, thread_gc, idle cleanup and slot reset do to it.
`S2` is the contract the S2 design must meet; no code implements it yet.

### Modes

- `Main`: `b04ea56650`.
- `S2Naive`: the activation alone. `turn_host` sends a thread without a selector to `configured_turn`; no first launch permit, and boot recovery and idle cleanup stay as in main.
- `S2`: the design contract.
- `MutS2*`: `S2` with one rule removed.

### Entries and transitions

| Entry | Meaning |
|---|---|
| `NewThread` | Herdr parent, new thread: no row, no selector (first human or bot message) |
| `FreshAfterKill` | Herdr parent, legacy row, tmux killed and selector cleared (the 11-26 18:12 launch) |
| `ResumeTmux` | Herdr parent, legacy row, tmux Missing, selector kept (an existing tmux thread) |
| `TmuxParentThread` | Thread under a tmux parent |

| Transition | Code |
|---|---|
| `Launch` | `intake_turn.rs:1643` `for_turn` → `turn_host.rs:200` `resolve`. Main answers Tmux at `:239-242`, then `provider_dispatch.rs:360-362`, `claude.rs:1799` and the tmux guards `tui_session_launch.rs:91-94,106-108` (own boot entry only), and `claude_tui/session.rs:499` logs the launch. Herdr: `herdr_launch.rs:550` Pending row. `S2Naive` without a permit: `turn_host.rs:446-458` `OWriterNotReady` |
| `Create` | `session_host/herdr/launch_host.rs:619` create; the answer may be lost |
| `Resolve` | In process: `herdr_launch/unplaced.rs` via `claude/herdr_turn/pending.rs:108`. After a restart: `recovery_engine/herdr_reader.rs:363`, which reads the channel's own boot entry only, so main and `S2Naive` skip a thread |
| `Rejudge` | A replayed input meets an unresolved Pending row: `turn_host.rs:239-241` `HostedHerdrUnconfigured` |
| `SubmitHerdr` | `claude/herdr_turn/first_input.rs` `submit_owned` |
| `Restart2` | Process restart: rows and panes stay |
| `Idle` | The turn ends and the thread stays idle past an hour (`db/dispatched_sessions/thread_gc.rs:69`) |
| `ReleaseIdle` | `discord/session_idle_cleanup.rs:75-81` skips a Herdr decision; `:87` skips a channel with a queued turn |
| `Gc` | `dispatched_sessions/hosted_cleanup/thread_gc.rs:78-89`, migration 0131 `agentdesk_hosted_execution_deletable` (legacy or retired rows only) |
| `SlotReset` | `auto_queue/runtime.rs:498-507` `host_decision_for_rows`: Bound → Herdr, Pending → Hold, both skipped |

### Rules

| Rule | Meaning |
|---|---|
| `NewThreadFollowsParent` | A new execution under a Herdr parent creates no tmux session, after restart, thread_gc and slot reset included |
| `ExistingTmuxStaysTmux` | A thread with a kept selector stays on tmux: no Herdr pane |
| `TmuxParentStaysTmux` | A thread under a tmux parent creates no Herdr pane |
| `NoInputRefused` | The first input is not refused (no loss) |
| `SingleSubmit` | The first input is submitted once (no duplicate) |
| `NoDuplicatePane` | At most one pane per thread |
| `FirstInputResolves` | Liveness: the first input is eventually placed and submitted |
| `EventuallyReleased` | Liveness: an idle execution is eventually released |
| `SlotRotates` | Liveness: an idle slot thread is eventually reset |

### Results

| cfg | expected | result |
|---|---|---|
| `S2MainFresh` | RED, the 18:12 launch | `NewThreadFollowsParent` in one step: legacy row → tmux launch |
| `S2MainAll` | RED | `NewThreadFollowsParent` |
| `S2NaiveAll` | RED | `NoInputRefused`, `FirstInputResolves`, `EventuallyReleased`, `SlotRotates` |
| `S2All` | GREEN (contract) | GREEN |
| `MutS2NoPermit` | RED | `NoInputRefused`, `FirstInputResolves` |
| `MutS2NoBootResolve` | RED | `NoInputRefused`, `FirstInputResolves` (Pending → restart → replayed input refused, three steps) |
| `MutS2NoRelease` | RED | `EventuallyReleased`, `SlotRotates` |
| `MutS2TabNoMarker` | RED | `NoDuplicatePane`; `FirstInputResolves` comes from the two-pane bound |
| `MutS2SelectorIgnored` | RED | `ExistingTmuxStaysTmux` |
| `MutS2ReplayResubmit` | RED | `SingleSubmit` (a contract mutant: whether a replay path really resubmits is open) |

The chart `thread-host-s2.chart.mmd` draws `S2Replay` (one new thread under the S2 contract, every step of its life) with the view `thread-host-s2.view.mjs`; `S2All` and `S2ExecAll` now exceed the 500-state chart budget.

### Outside the S2 section

- Workspace and tab layout: one pane count stands for placement. The parent-workspace tab is a design question.
- Output protection of the first turn (`source_policy`, the key fence) and placeholder settlement.
- Codex threads, routine process threads (S1r), and consent card lifecycle.
- Whether `FreshAfterKill` should run on Herdr is a design question; the contract follows design delta 4 (no selector → Herdr).

### S2 contract refinement (design-s2-1 §7)

Written against `b52e052e24e13781569050ec940eb35b9496ed54` (prod equal to `b04ea56650`; `origin/main` `c28732c52c` does not touch these files).
The pro design (`design-s2-1`, built on `refs/review/i8118-s2-prep-1`) asked for six refinements; each is a transition or variable with a code coordinate.
The configs of §7.1 keep their results; the new entries and rules live in new configs only.

| Refinement | Model | Code |
|---|---|---|
| Execution facts | Entries `LiveTmuxNoSel` (legacy row, tmux Present, no selector), `SelUnknown` (row read fails), `RetiredNative` (own Retired Herdr row); states `Unread`, `Placed` | `host_decision.rs:283-289` presence; `turn_host.rs:233-238` row read refusal; `turn_host.rs:94-104` a Retired trace is no Herdr trace, so main answers Tmux at `:242` |
| turn_host has no tmux probe | `LiveTmuxSeenDead`: activation alone treats a live tmux without a selector as dead | `turn_host.rs:200-252` (only `return_plan`'s marker at `:133`) |
| Fresh intent vs permit | `late`: an ordinary fresh adoption waits in the owner's WRITER_HELD hold and goes on at `OrdinaryReady`; a late child needs the permit | `channel_policy/children.rs:205-212`; `tui_o/cutover/claude_thread.rs:14-22`; `provider_dispatch/owner_input.rs:192-224`; `tui_o/writer/host/first_init.rs:282` |
| Unsent successor | `unsent`: an unplaced run retired before its create lets the next nonce take a permit | `herdr_launch.rs:684-715` (design Q3) |
| Resolve split | `Resolve` adopts to `Placed`; `Bind` binds after own SessionStart and source | `herdr_launch/unplaced.rs:229-311`; `tui_prompt_relay/herdr_source.rs:185,267` |
| Current seed vs plan | `judged`: set only at `Bind`, cleared at release and restart (S2 seeds a Bound row at boot) | `thread_host.rs:87-97`; `turn_host.rs:165,171-187`; design C9 `runtime_bootstrap.rs:302-311` |
| Slot reads the release state | A Retired row is reset whatever its next host | `auto_queue/runtime.rs:498-507,553-595`, `host_teardown_gate.rs:223-251` (main admits a confirmed legacy row only) |
| Replay unknown | `receipt`: a restart between the key and the receipt keeps the input Unconfirmed; `Settle` | `queued_head/v2/retained.rs:77,122-146` |

New rules: `LiveTmuxStaysTmux`, `RetiredFollowsHerdr`, `SeedMatchesBound`; liveness `FirstInputClassified`, `FirstInputSettles`.

| cfg | expected | result |
|---|---|---|
| `S2ExecMain` (Main; LiveTmuxNoSel, SelUnknown, RetiredNative) | RED | `RetiredFollowsHerdr` (1 step: own Retired row → tmux launch), `NoInputRefused` (1 step: unreadable row refused), `FirstInputResolves` |
| `S2ExecNaive` (activation alone, seven entries) | RED | `LiveTmuxStaysTmux` (1 step), `NoInputRefused`, `SeedMatchesBound` (a late refusal recorded as Herdr), `FirstInputResolves`, `EventuallyReleased`, `SlotRotates` |
| `S2ExecAll` (S2, seven entries) | GREEN | GREEN |
| `MutS2ProbeSkipped` | RED | `LiveTmuxStaysTmux` |
| `MutS2NoFreshSuccessor` | RED | `FirstInputResolves` (Pending → restart → retired unsent → no permit) |
| `MutS2SeedOnAdopt` | RED | `SeedMatchesBound` |
| `MutS2PlanSeeds` | RED | `SeedMatchesBound` |
| `MutS2IgnoreVerified` | RED | `SeedMatchesBound` |
| `MutS2SlotFuturePolicy` | RED | `SlotRotates` (released, then gc'd, still asked its next host) |
| `S2Replay` (S2, NewThread) | RED on the claim only | `FirstInputSettles` (restart between key and receipt leaves Unconfirmed); `FirstInputClassified`, `SingleSubmit`, `NoInputRefused` GREEN |

Counterexamples checked against code: `S2ExecMain` both 1-step paths (`turn_host.rs:233-238`; `turn_host.rs:224,236,98-99,242`). `S2ExecNaive` `LiveTmuxStaysTmux` rests on the absence of a probe in `turn_host.rs:200-252`. Whether a refused input is dropped or returned to its author is outside the model.
The contract assumptions behind the liveness rules are a local endpoint, a placeable parent, an O writer that recovers, fair workers and terminate permission on (design §7.3).

### Design w2 (review-design-s2-1 P1 1, 2, 3, 5, 7)

Written against `b52e052e24e13781569050ec940eb35b9496ed54`.
The independent review of design w1 found eight P1 defects; the model takes the five on the first turn, the boot order and the restart seed.
Mode `S2` is now the w2 contract; each w1 defect is a `MutW1*` mutant.
The new entries and rules live in new configs only, and every earlier config keeps its result.

| P1 | Model | Code |
|---|---|---|
| 1 first key before Bind | `Reserve` then `SubmitHerdr` from `Placed`; `Bind` needs the key (`hkey`). `MutW1BindFirst` keys only a Bound pane | `claude/herdr_turn/first_input.rs:534-601` (bind after the transcript's first record), `claude/herdr_turn.rs:752-777`, `tui_prompt_relay/herdr_source.rs:177-190` |
| 2 exact retry reservation | Entry `RetryNew`; the reservation is required in the common write. `MutW1RetrySkipsReserve` keys without it | `intake_turn/worker_entry.rs`, `queue_io/input_owner/ingress.rs:415-417`, `claude/herdr_turn.rs:770` |
| 3 default dispatch reset | Entry `DispatchNew`; `DispatchReset` reads a confirmed vacant child's reset as fresh intent. `MutW1ResetRefuses` (and activation alone) refuse it and end the turn | `src/dispatch/dispatch_context.rs:205-212`, `intake_turn.rs:867-888`, `admin_host_guard.rs:96-142` |
| 5 boot gate and stale Bound | Entry `StaleBound` (a Bound row whose pane is gone, right after a restart) and one other channel's work. `BootNoGate` (main), `BootRetireDead` (w2), `RelayRetire`, `OtherServe`. `MutW1BootGateBlocks` waits on the Bound forever | `discord/runtime_bootstrap.rs:298-340`, `tui_prompt_relay/rehydration.rs:270-274`, `recovery_engine/herdr_reader.rs:436-470` |
| 7 restart seed | Entry `RestartVacant`; `CmdRestartVacant` adopts the V2 owner then seeds. `MutW1RestartNoSeed` has no owner, so `Seed::of` fails | `commands/restart/herdr.rs:279-310`, `queue_io/input_owner/restart_seed.rs:56-58` |

New rules: `KeyAfterReservation` (no first key before its output reservation) and liveness `BootServesOthers` (a stale Bound child never stops other channels' work at boot).

| cfg | expected | result |
|---|---|---|
| `S2W2All` (S2; NewThread, RetryNew, DispatchNew, RestartVacant) | GREEN | GREEN |
| `S2W2Main` (Main; RetryNew, DispatchNew, RestartVacant) | RED | `NewThreadFollowsParent` |
| `S2W2Boot` (S2; StaleBound) | GREEN | GREEN |
| `S2W2BootMain` (Main; StaleBound) | GREEN (control: main has no seed gate) | GREEN |
| `MutW1BindFirst` | RED | `FirstInputResolves` (stuck at `Placed`: Bind waits for the key, the key waits for Bound) |
| `MutW1RetrySkipsReserve` | RED | `KeyAfterReservation` (3 steps) |
| `MutW1ResetRefuses` | RED | `NoInputRefused` (1 step), `FirstInputResolves` |
| `MutW1BootGateBlocks` | RED | `BootServesOthers` (0 steps: the gate waits forever) |
| `MutW1RestartNoSeed` | RED | `FirstInputResolves` |

Each w1 counterexample was checked against the code coordinates in the table above. The other three P1 (4 command unsent after a tab create, 6 slot archive before settlement, 8 per-provider current execution) are covered by production tests in the design, not by this model.

### S2-J launch judgement

The `S2ExecAll` and `S2ExecMain` results above describe the model. The Rust regression `thread_launch_decision_table_pg` exercises the seven entries and compares the policy with the flag off against the existing keyed decision. It also checks the synchronous base answers for cached Herdr executions at the parent's endpoint and at a different endpoint. The cached decision on the base returns Tmux when the execution row is unreadable.

| Model entry or transition | Code and result |
|---|---|
| `NewThread` and `FreshAfterKill` → `Launch` | `src/services/session_host/thread_launch.rs:90,122,134` selects Herdr Fresh for a Claude thread with tmux and selector both absent when enabled. The flag-off result is Tmux. |
| `ResumeTmux` → `LaunchHost` | `src/db/dispatched_sessions/hosted_execution.rs:296,318` reads the selector with the hosted record. `src/services/session_host/thread_launch.rs:122,134` keeps Tmux when the selector is present. |
| `LiveTmuxNoSel` → `LiveTmuxStaysTmux` | `src/services/session_host/tmux_host.rs:218` supplies presence. `src/services/session_host/thread_launch.rs:134` keeps a live session on Tmux even without a selector. |
| `TmuxParentThread` → `LaunchHost` | `src/services/session_host/thread_host.rs:24` resolves the policy. `src/services/session_host/thread_launch.rs:70` selects Tmux. |
| `SelUnknown` → `ReadRecovers` | `src/services/turn_host.rs:153` distinguishes missing and unread. `src/services/session_host/thread_launch.rs:86,123,135` holds on an unread row, an unqueried selector required for launch, or a failed tmux probe. |
| `RetiredNative` → `LaunchHost` | `src/services/session_host/thread_launch.rs:106,134` checks the owner before selecting Herdr Fresh and checks the endpoint when the row has a stored location. A Retired row without a location still goes through the tmux presence check. `src/services/turn_host.rs:142` supplies the completed return evidence that lets a retained selector keep Tmux. |
| `Pending` and `Placed` → `Bound` | `src/services/session_host/thread_launch.rs:95,154` holds Pending and observes the verified Bound pane when enabled. `src/services/session_host/herdr_registry.rs:370` uses the registered read-only host. The flag-off Bound result follows the row verification in `src/services/turn_host.rs:349`. |

| Entry point | S2-J path |
|---|---|
| `src/services/session_host/thread_host.rs:137,142,147` | The cached next-host decision delegates to `src/services/session_host/thread_launch.rs:175`. |
| `src/services/discord/queue_io/input_owner/claude_handoff.rs:273` | Uses `next_is_herdr`. |
| `src/services/discord/router/intake_gate/busy_inject.rs:110` | Uses `next_is_herdr`. |
| `src/services/discord/turn_presence/activity/unbound/completed_scheduled.rs:162` | Uses `next_is_herdr`. |
| [당시 thread context 시험](https://github.com/itismyfield/AgentDesk/blob/80fd088005872462e1af934d1950cf055523fd22/src/services/discord/router/message_handler/headless_turn/isolated_context_thread_tests.rs#L376) | Exercises `next_is_herdr` for a thread. |
| `src/services/turn_host.rs:167,177,214,384,409,673` | Turn selection, read-only observation and admission retain the existing policy. |
| `src/services/session_host/host_decision.rs:75,86,105,151` | Command, cleanup and input query the current execution. |
| `src/services/session_host/thread_launch.rs:46,60` | Observation-based launch judgement exercised in `src/services/session_host/host_decision_tests.rs:57`. S2-W owns the operational connection. |
