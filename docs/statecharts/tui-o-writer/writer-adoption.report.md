# Writer adoption and the TUI Legacy body (#7651 stage 1)

Code baseline: `13f9acdd9a0f5e3aa500d20cd1b9a31a91e7ced4`; line numbers below are at this change's head, which moves `channel_policy.rs`, `channel_policy/adoption.rs` and `cutover/channel_gate.rs`. The stage-1 behavior is plan r2 with its r2.1 corrections (lane `report-p1-2.md`); `Fix = "gateOnly"` is that plan without the warm takeover from the Legacy delivery frontier.

One TUI-bound channel carries one turn; one non-TUI channel in the same config carries a headless turn. The model checks who posts the TUI turn's body, when its row and the watcher dispatch may be settled, and whether a held turn is eventually answered.

## Values and where they come from

| Variable | Values | Code |
|---|---|---|
| `sel` | default, explicitOff, listExcl, lateOff, defaultOff | `shadow/tap.rs:61-67`, `channel_policy.rs:73-134` (implicit default off when no cluster ids or a binding is rejected) |
| `site` | home, foreign | `channel_policy/adoption.rs:384-390`; off the home `seeded` makes no candidate (`channel_policy.rs:316-324`) |
| `root` | runtime root present or not | `channel_policy/adoption.rs:419-421` reads every channel as `Held` without a root |
| `exec` | none, permit, unverifiedHeld | `channel_policy.rs:446-513`, `ownership/execution.rs:72-78`, gate `cutover/channel_gate.rs:461-471` |
| `bound` | none, fresh, withOutput | `writer/late_adopt/codex.rs:205-207` (no new bind, Retry), `late_adopt/codex/prefix.rs:205-213` with `codex.rs:229-230` (bound rollout already has output, Skip) |
| `store` | none, init, damaged | `channel_policy/adoption.rs:414-439` |
| `adopt` | None, Pending, Deferred, Committed, Held, Released, Refused | `channel_policy/adoption.rs:16-28`; `Refused` is the stage-1 refusal (plan r2 G5) |
| custody | another turn's row, pending start or open intake; the held turn's own row | `runtime_bootstrap/o_writer_host.rs:306-339`, `writer/deferred.rs:89-92`; the kinds block alike, so the model keeps whose custody it is |
| `attempts` | 0..3, tmux absent | `discord/inflight.rs:349-352`, `recovery_paths/shared.rs:156-171` |

Actions map to the bridge tick and terminal (`turn_bridge/stream_tick.rs:389-397`, `terminal_outcome_delivery.rs:440-453`), restart recovery (`recovery_engine/completion_delivery.rs:117-151`), the watcher dispatch finalizer (`tmux_watcher.rs:2351-2392`), the takeovers (`late_adopt.rs:182-186`, `late_adopt/codex.rs:203-310`), the stale end-of-file handoff (`writer/deferred.rs:26-29`), refusal (`writer/host.rs:659-678`, `host/first_init.rs:79-80`, `writer/activation.rs:223-225`) and headless delivery (`turn_bridge/headless_delivery.rs:588-608`).

A restart keeps the turn: a running turn's bridge is restored and judges again (`restore_inflight.rs:2378`); a held row waits for the once-per-boot recovery.

## Rules

- `NoLegacyBodyOnTui`: Legacy posts no body on the TUI channel.
- `AnswerAtMostOnce`: O and Legacy together post the turn at most once.
- `UnadoptedNotOwned`: without an O store the gate never answers that O owns the body.
- `RowClearedHasEvidence`, `NoEarlyDispatch`: the row and the watcher dispatch settle only after a post, or while the O store owns the turn's range unposted.
- `HeldBodyNotSkipped`: a commit while the turn is held starts at the Legacy delivery frontier, not at the end of file.
- `OtherCustodyBlocks`: no commit while another turn's custody is open.
- `HeadlessKept`: the non-TUI turn is never held and posts its body.
- `HeldTurnAnswered` (PROPERTY): a held turn on an adoptable channel (home, default selection) is posted by O unless a refusal happened.
- `AdoptionSettles` (PROPERTY): a Deferred adoption with a turn on an adoptable channel commits unless a refusal happened.
- `RowEventuallySettled` (PROPERTY): a turn O posted gets its row settled.

`rejected` records any refusal: the `Reject` action, and a seed that is `Refused` (no runtime root, or an unverified execution view without a store). `Reject`, `Input`, `Restart`, the stale handoff and the watcher finalizer carry no fairness; writer, recovery and turn-end actions are weakly fair.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| Config | Fix, Mut | Breaks |
|---|---|---|
| Main | main | `NoLegacyBodyOnTui`, `UnadoptedNotOwned`, `RowClearedHasEvidence`, `NoEarlyDispatch`; liveness `AdoptionSettles` |
| GateOnly | gateOnly | `HeldBodyNotSkipped`, `RowClearedHasEvidence`; liveness `HeldTurnAnswered`, `AdoptionSettles` |
| Stage1 | stage1 | none |
| OwnedMut | stage1, a held body read as owned | `UnadoptedNotOwned`, `RowClearedHasEvidence` |
| UnadoptedOwned | stage1, refusal kept as Held and the execution view answering owned | `UnadoptedNotOwned`, `RowClearedHasEvidence` |
| ExemptAll | stage1, every custody exempt | `OtherCustodyBlocks` |
| WatcherNoGuard | stage1, dispatch without evidence | `NoEarlyDispatch` |
| BudgetMut | stage1, waiting and refusal counted in the recovery budget | `RowClearedHasEvidence` |
| HeadlessMut | stage1, the non-TUI turn held too | `HeadlessKept` |

Main's violations are code paths on the baseline. Legacy posts the Deferred turn (the 11-08 trace: Deferred seed, a bound rollout with output skipped, warm input, Legacy W14/W10). Without a runtime root, or with an execution view and no store, the gate answers owned (`adoption.rs:419-421`, `channel_gate.rs:461-471`), so the bridge commits and the watcher settles with nothing posted. GateOnly holds the body but the warm channel never commits, or commits at end of file and skips the held turn.

## W33 stale-leak watchdog without a Legacy body (#7651 D20)

`RecoveryBody` takes only an `owned` answer; a `legacy` one posts nothing. The nine stage-1 configs keep their `expected.tsv` rows.

| Transition or entry | Code |
|---|---|
| `RecoveryBody` owned / typed TUI / settle | `health/recovery.rs:452` peek and `:613` claim; `:460` → `recovery/leak_recovery_ledger.rs` `leak_recovery_tui_resend_cut` returns before any Discord call; a fully confirmed ledger settles at `health/recovery.rs:836` |
| `HeadlessTerminal` | non-TUI or untyped rows keep the W33 EDIT `:634` and POST `:666` |
| Watchdog, wake | `runtime_bootstrap/framework_setup.rs:166` → `recovery/stall_watchdog_task.rs:12` → `recovery/watchdog_pass.rs:674`; woken by `stream_loop/provider_recovery.rs:85`, `message_handler/foreign_row.rs:93` |
| Boot, manual | restart-mode and rebind-origin rows return at `health/recovery.rs:396`; W33 has no manual caller |

## Left out, and how it relates

- Codex turn-mode confirmation (`cutover.rs:81-91`) waits for input after a commit; it does not change adoption.
- Herdr row-end and restarted inflight notices use the W30 transitions below.
- Watcher streaming (W02) uses the same gate; only the terminal and dispatch are modelled.
- The output lock and delivery lease (`terminal_outcome_delivery.rs:735-757`) prevent duplicates; a held body takes no lease.
- Turn presence keeps a held turn Busy; that is `turn-presence`'s `EventuallyStableBusy`.
- Census instrumentation (denominators, end evidence) is an observation contract checked by Rust tests.
- tmux presence: with tmux alive the recovery budget never clears a row, so only the absent case is modelled.

## W30 restart recovery notice (#7651 D19)

Baseline `68695a5794`. W30 separates a verified execution end, the notice reservation and its remote result, and O's commit of the answer. The same durable episode slot arbitrates direct sends and existing O notice intents. The direct path makes one fresh notice attempt and leaves its reservation in place after an uncertain response. An older row without a usable episode key can settle without a notice. An O body commit still requires its own delivery evidence.

| TLC 1.7.4 config | `NoLegacyBodyOnTui` | `RowClearedHasEvidence` | `W30NoticeAtMostOnce` | `W30NextInputRuns` |
|---|---|---|---|---|
| `WriterAdoptionW30Before` | RED, Legacy sends before adoption | GREEN | GREEN in the successful settle | RED, no transport confirmation can hold the row |
| `WriterAdoptionW30After` | GREEN | GREEN, verified end admits clear | GREEN across a second boot | GREEN with an unknown notice result |

`WriterAdoptionStage1` also passes. The model assumes definitive end evidence and fair local settlement, release of other custody, and queue reevaluation. The remote notice action has no fairness assumption. O publication is independent, even for an already adopted channel that also has a notice.

| Transition or entry point | Production coordinates and effects |
|---|---|
| `RecoveryBody` | `src/services/discord/recovery_engine/completion_delivery.rs:426,440–450` selects the body-free path for a known Claude/Codex TUI row and returns `NoticeOnly`. The inherited identity refusal and process-thread gates precede it. |
| `W30Notice`, `W30Reboot` | `src/services/discord/recovery_engine/restart_notice.rs:20–51` reserves the episode and schedules the existing one-shot notice transport. `src/services/tui_o/store/restart_notice.rs:87–116` shares the immutable reservation with `record`, including across boots. |
| `OPost` | `src/services/tui_o/writer/deliver.rs:488` publishes and commits O pieces under the writer ledger protocol. The W30 direct send invokes no body commit or anchor binding. |
| `W30Clear`, Herdr row end | `src/services/discord/recovery_engine/herdr_row_end.rs:341` enters W30. The committed execution observation admits the guarded row clear at `:283–306` and the queue wake at `:311`. |
| `W30Clear`, changed routing | `src/services/discord/recovery_engine/routing_orphan.rs:164–175` passes the outcome to the shared restart disposition. |
| `W30Clear`, ownerless dead pane | `src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs:94–111` admits confirmed death and passes the outcome to the same disposition at `:129`. |
| `W30Clear`, missing pane on restore | `src/services/discord/recovery_engine/restore_inflight.rs:1598,1615` keeps the termination audit and passes the outcome to the same disposition. |
| `W30NextInput` | `src/services/discord/recovery_paths/shared.rs:165` admits the normal finish and clear. `src/services/discord/recovery_paths/restart.rs:112–129` wakes the queue after successful clear. `src/services/discord/queue_io/input_owner/closed.rs:42` schedules the reevaluation. |

The three shared recovery transport calls in `completion_delivery.rs` still cover non-target W30, W31 and W32. The new direct W30 notice uses a separate non-body census row. The nested recovery module stays in the existing `discord::recovery_engine` partition.

## Provider selection at boot (#8654)

`SwitchSpec` explores boots starting with AGY or Claude, up to three provider changes across restarts, and a peer channel that keeps its pane writer. A pane `init` and an AGY spool each carry an immutable byte token once written. An AGY selection with preserved pane state keeps its configured membership and has neither an effective pane writer nor a shadow target for that boot. A Claude boot can readopt its existing `init` or publish a first `init` alongside an AGY-only spool. The Rust adoption path holds unreadable, orphaned or era-only pane state.

| Model transition | Rust entry points |
|---|---|
| `SwitchInit` | `BootChannels::validate` splits configured memberships in `src/services/tui_o/channel_policy.rs`. |
| `SwitchBoot` | `seeded_from_store` in `src/services/tui_o/channel_policy/children.rs` reads adoption and restores persisted children. `AgySelection::isolate_pane_stores` removes conflicts from both effective selections. `AlarmRouter::provider_conflict` adds the health reason and logs the store path. |
| `SwitchRecordSpool` | `AgySpool::reserve` and `AgySpool::commit` in `src/services/tui_o/store/agy_spool.rs` publish the AGY prefix and checkpoint. |
| `SwitchCommit(ch)` | `activation::activate_with` uses the same `OStore::has_pane_artifacts` check as boot. `OStore::begin_era_as` publishes the first `init` and seals the era. |
| `SwitchReboot` | `src/bootstrap.rs` installs a fresh boot projection. `BootChannels::eq` compares configured membership during live reload. |

Herdr readiness reads the shared output gate in `src/services/herdr_launch.rs`. tmux reads the gate through `peek_o_owns_tui_output_for_channel_tmux`. Writer recovery in `src/services/tui_o/writer/host/recover.rs` excludes isolated channels from interrupted era repair. A persisted pane thread inherits the kind of its verified parent and stays held when that parent is isolated. AGY recovery in `src/services/discord/runtime_bootstrap/queued_recovery/agy_shadow.rs` skips isolated destinations during discovery, and `BootChannels::agy_target` requires an eligible direct channel or verified parent before replay.

`WriterAdoptionProviderSwitch.cfg` checks boot progress, peer independence, pane readoption and first activation, shadow isolation, and preservation of the two stores.
