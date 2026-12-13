# Native completion records

`NativeCompletionRecord.tla` models the recording step between a durable native result and the existing row cleanup. The live boundary is `turn_finalizer/actor_state.rs::submit_native`. Boot reaches the same recorder from `turn_finalizer/native_restore.rs::BootInputs::restore` and `RestoredInput::settle_saved`. The recorder uses the settlement proven by its caller. Cleanup revalidates the result before removing the row. A startup recovery can verify the durable channel identity with an empty in-memory session map.

## Native control lock contention

The completion model begins at a durable result and abstracts registry lock acquisition. The watcher model covers terminal stall recovery separately.

- **Invariant.** A busy cache, history file or pending publication leaves the clear and settlement state intact for the next attempt.
- **Liveness.** With durable Executed evidence and the AFTER_CLEAR turn still owning its channel, the turn's new provider session ID is eventually stored.

| Entry point | Behavior |
|---|---|
| `turn_orchestrator/closed_verdict.rs::clear_or_refused` → `clear_channel.rs::clear_channel_state` | Clear retries busy admission asynchronously for up to 3 seconds, with the original actor token guarding each retry. |
| `history/v2/native_control.rs::try_with_transaction_cache` | Each lock is probed immediately. `native_not_sent` retries a busy result asynchronously for up to 1.5 seconds. |
| `turn_finalizer/native_resubmit.rs::Seen::record` | A busy result makes the job eligible for retry after backoff, even at the same registry revision. |
| `turn_finalizer/actor_state.rs::submit_native` → `terminal_handler.rs::prepare_saved_notice` | The Executed result reaches `native_completion.rs::record_selector` before actor cleanup. |

The table covers the completion entry points audited for this slice.

| Entry | Bridge or watcher coordinate | Native disposition and coordinate |
|---|---|---|
| P1 | `src/services/discord/turn_bridge/mod.rs:689` before-start stop | Existing control intent in `src/services/discord/turn_finalizer/native_policy.rs` and `src/services/discord/turn_finalizer/terminal_handler.rs:266`. |
| F1 | `src/services/discord/turn_bridge/post_loop_finalize.rs:184` placeholder | Bridge display cleanup. O owns native publishing. |
| F2 | `src/services/discord/turn_bridge/post_loop_finalize.rs:244` child-session abort | Bridge transport error handling. |
| F3 | `src/services/discord/turn_bridge/post_loop_finalize.rs:263` orphan tool line | Bridge status display. |
| F4, C18 | `src/services/discord/turn_bridge/post_loop_finalize.rs:281`, `src/services/discord/turn_bridge/completion_postlude.rs:635` API friction | Follow-up with memory effects. |
| F5 | `src/services/discord/turn_bridge/post_loop_finalize.rs:341` retry body | Bridge requeue presentation. |
| F6 | `src/services/discord/turn_bridge/post_loop_finalize.rs:346` review dispatch guard | Follow-up with review dispatch completion. |
| F7 | `src/services/discord/turn_bridge/post_loop_finalize.rs:409` empty response telemetry | Bridge observation. C15 records a native empty scheduled response. |
| F8, C5 | `src/services/discord/turn_bridge/post_loop_finalize.rs:450`, `src/services/discord/turn_bridge/completion_postlude.rs:204` session statuses | S2 session status work. |
| F9, C25 | `src/services/discord/turn_bridge/post_loop_finalize.rs::finalize_bridge_terminal` queue release | Existing native wake in `src/services/discord/turn_finalizer/terminal_handler.rs::NativeCleanup::drive`. |
| F10, C4, C23 | `src/services/discord/turn_bridge/post_loop_finalize.rs:673` finalizer and inflight cleanup | Existing native mailbox, terminal receipt (`terminal_handler.rs::record_native_terminal`, committed before the row goes), row CAS and cleanup acknowledgement in `src/services/discord/turn_finalizer/terminal_handler.rs::NativeCleanup::drive` and `src/services/discord/turn_finalizer/native_restore.rs::RestoredInput::drive`. |
| T1, T14 | `src/services/discord/outbound/delivery_record.rs` completion ledger | O publishing retains delivery custody. |
| T2, T11, T12 | `src/services/discord/tmux_watcher.rs:2251` turn-view reactions | The Claude native recorder settles the first intake message at `src/services/discord/turn_finalizer/native_completion.rs:74`. The watcher and finalizer hooks continue to serve their own targets. |
| T3, T4, T5 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs` recovery and interruption branches | Native disposition and O notices retain custody. |
| T6 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs` delivery and lease | O writer owns native Discord delivery. |
| T7 | `src/services/discord/tmux_watcher.rs:1445` scheduled outcome mirror | `src/services/discord/tmux_watcher/commit_decisions.rs:39` excludes native pins before the row mutation. C15 classifies the proven range independently. |
| T8 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs` rollover prefix cleanup | Bridge streaming display. |
| T9 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs` TUI quiescence and requeue | Existing native closer proof in `src/services/discord/turn_finalizer/native_terminal.rs`. |
| T10 | `src/services/discord/turn_bridge/completion_guard.rs:550` work dispatch | `src/services/discord/turn_finalizer/native_completion.rs::write` reuses bridge work completion. |
| T13 | `src/services/discord/turn_bridge/terminal_outcome_delivery/` last-turn time | Follow-up display state. |
| C1, C2 | `src/services/discord/turn_bridge/completion_postlude.rs` context and footer | O's `tui_o/writer/turn_summary.rs` owns the footer. |
| C3 | `src/services/discord/turn_finalizer/completion_admission.rs` admission release | Existing native custody in `src/services/discord/turn_finalizer/actor_state.rs::handle_native` and `src/services/discord/turn_finalizer/native_restore.rs::restore`. |
| C6 | `src/services/discord/turn_bridge/completion_postlude.rs:256` isolated session close | S1 keeps the existing session lifecycle. Native holds can include an isolated scheduled row. |
| C7 | `src/services/discord/turn_bridge/completion_postlude.rs` watcher resume | O retains its native channel. |
| C8 | `src/services/discord/turn_bridge/completion_postlude/channel_writeback.rs:86` completion scope | `src/services/discord/turn_bridge/completion_postlude/channel_writeback.rs::native_completion_scope` recognizes the durable channel key and its promoted aliases, then applies the existing scheduled/legacy scope and routine ownership. Per-run presentation determines `channel_context`. |
| C9 | `src/services/discord/turn_bridge/completion_postlude.rs:342` memory history | Follow-up session writeback. |
| C10 | `src/services/discord/turn_bridge/completion_postlude.rs:342`, `:389` session identity | `src/services/discord/turn_finalizer/native_completion.rs::record_selector` stores the run's own session as the channel's stored and cached provider selector. A channel cleared since the turn began, an isolated run and a protected request without an ordinary classification keep what they had; a pane that already rotated keeps its new session. |
| C11 | `src/services/discord/turn_bridge/completion_postlude/prelude_lifecycle.rs:166` prelude consumption | S2. A confirmed prelude can be injected again before that work lands. |
| C12, C13 | `src/services/discord/turn_bridge/completion_postlude.rs:420` feedback and WIP reminders | Follow-up intake context. |
| C14 | `src/services/discord/turn_bridge/completion_postlude.rs:504` completion telemetry | Follow-up observations. |
| C15 | `src/services/discord/turn_bridge/completion_postlude.rs:551` scheduled outcome | `src/services/discord/turn_finalizer/native_completion.rs::write` records the exact range, including `EmptyResponse`. `src/services/discord/tmux_watcher/path_b_record.rs::settle_committed_range` excludes its own native pin. `src/services/discord/receipt_settle.rs:186` excludes native-owned mirrors from boot settlement. |
| C16 | `src/services/discord/turn_bridge/completion_postlude.rs:565` transcript | `src/services/discord/turn_finalizer/native_completion.rs::read_run` and `write` persist the non-empty range for the current row. The structured row ID also controls transcript attribution. `src/services/discord/tmux_watcher/path_b_record.rs::persist_transcript` checks custody on its selected row. |
| C17 | `src/services/discord/turn_bridge/recall_feedback.rs:151` memento stats | S2 with common-parser `ToolResult` translation. |
| C19 | `src/services/discord/turn_bridge/completion_postlude.rs:672` analytics | S2. |
| C20 | `src/services/discord/turn_bridge/completion_postlude.rs` memory capture and reflect | Follow-up backend effects. |
| C21, C22 | `src/services/discord/turn_bridge/completion_postlude.rs` metrics and restart report | Existing bridge observations and restart handling. |
| C24 | `src/services/discord/turn_finalizer/completion_admission.rs` rejected handoff | Existing native actor admission and custody checks. |

## Watcher, recovery and dispatch boundaries

| Entry | Coordinate | Custody decision |
|---|---|---|
| Watcher pre-panel release | `src/services/discord/tmux_watcher.rs:1734`, `src/services/discord/turn_finalizer/cleanup/terminal_release.rs:53` | The pinned native row keeps its mailbox and managed inflight file. |
| Watcher committed cleanup | `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:262`, `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:312` | Checks the late row's custody before clearing. An independent legacy late row keeps its usual identity and stale-range checks. |
| Watcher fresh-idle cleanup | `src/services/discord/tmux_watcher/no_result_exits.rs:398`, `src/services/discord/tmux_watcher/no_result_exits.rs:453` | Checks the pinned row's custody before receipt, row clear and finalizer submission. |
| Watcher stall and boot stale reaping | `src/services/discord/tmux_watcher/stall_exit.rs`, `src/services/discord/inflight/removal/boot_reaper.rs` | Adjacent cleanup retains existing authority and is outside the recording liveness premise. |
| Recovery completion | `src/services/discord/recovery_engine/restore_inflight.rs:421`, `src/services/discord/recovery_engine/restore_inflight.rs:1088`, `src/services/discord/recovery_engine/restore_inflight.rs:1354`, `src/services/discord/recovery_engine/restore_inflight.rs:1563` | `receipt_settle.rs::settle_boot` excludes native-held rows before these legacy branches can infer work or remove a row. |
| Watcher work dispatch | `src/services/discord/tmux_watcher.rs` → `src/services/discord/tmux_watcher/path_b_record.rs` (`finalize_dispatch`, `native_owns_work`) | Suppresses a watcher completion if the pin or late row has native custody and a structured dispatch ID. Otherwise the watcher fallback completes implementation and rework. |
| Native work dispatch | `src/services/discord/turn_finalizer/native_completion.rs:192` | Uses the structured row ID. The reused helper covers implementation and rework. Exactly-once completion assumes successful lookup, write, and retention of the native row. |
| Intake dispatch selection | `src/services/discord/router/message_handler/intake_turn/dispatch_runtime.rs:54`, `src/services/discord/router/message_handler/intake_turn.rs:1423`, `src/services/discord/router/message_handler/intake_turn.rs:1521` | A first lookup hit pins its protected decision for prompt, row and webhook. A miss preserves the late lookup, prefix fallback and protection check. A verified ID with no details appears in the prompt without a generic completion contract. |

## Startup, contention and dispatch evidence

| Entry | Coordinate | Completion boundary |
|---|---|---|
| Process startup, new restart generation | `src/services/discord/runtime_bootstrap.rs:312` calls `runtime_bootstrap/native_input.rs::prepare_native_boot`, then `turn_finalizer/native_restore.rs::BootInputs::restore` | The sessions map starts empty. Bulk restore registers custody and sends cleanup only for inputs whose durable result reached recording. |
| Late boot result, restored source and incarnation retry | `src/services/discord/turn_finalizer/native_supply.rs::saved_live`, `Job::Boot`, and the boot offer | Saved live work re-enters `submit_native`. Boot work enters `RestoredInput::settle_saved` and shares `prepare_completion` with bulk restore. |
| Ordinary channel identity | `src/services/discord/session_locator.rs::owns_completion_key` | A single PG read checks the Claude provider, bot token hash, Discord channel and primary key or same-session alias. A missing canonical row uses the legacy key resolver. Lookup failure or a different identity keeps the native turn isolated. |
| Live prepare and contention | `src/services/discord/turn_finalizer/actor_state.rs::submit_native`, `terminal_handler.rs::NativeCleanup::prepare_notice` | The result may be recorded with the same verified settlement while another channel holds the registry lock. A failed prepare or cleanup verification returns an error with the row still pending. |
| Boot prepare and contention | `src/services/discord/turn_finalizer/native_restore.rs::RestoredInput::prepare_completion` and `drive` | Preparation obtains and validates the current result. The shared recorder uses that settlement. The actor revalidates before its CAS. |
| Native supply preflight | `src/services/discord/turn_finalizer/native_supply.rs::durable` | A failed lock probe returns a retryable error before saving or submitting. |
| Fenced operator teardown | `src/services/discord/commands/control/clear_teardown/execution_cleanup.rs::read_native_completion` | An exact withheld routing receipt and a physical-source observation can authorize archive of the routing owner. |
| Watcher receipt and admission retry | `src/services/discord/tmux_watcher/path_b_record.rs::record_receipt`, `src/services/discord/receipt_settle.rs::settle_marked_row`, `router/message_handler/foreign_row.rs` | The watcher can commit a terminal receipt. Admission and boot share the custody check before deleting a row with a committed receipt. |
| Boot receipt, committed mirror and fallback | `src/services/discord/receipt_settle.rs::settle_boot` and `BootReceipts::settle_cleared` | Native-held rows stay on disk for native recovery. The ordinary restore input and its cleared-row receipt fallback take rows outside native custody. |
| ID-less input producers | `src/services/discord/router/message_handler/headless_turn.rs:1214` and `router/message_handler/intake_turn/dispatch_runtime.rs` | The headless row can have no structured ID even when its text includes a header. Protected intake can intentionally omit the ID. The shared native writer preserves either absence. |
| Native work and transcript consumers | `src/services/discord/turn_finalizer/native_completion.rs::write`, `src/db/session_transcripts.rs::dispatch_has_assistant_response_db`, `src/dispatch/dispatch_status.rs` | Both native writes use the row ID. Initial and retried work evidence checks query that exact stored ID. |
| Legacy watcher and recovery attribution | `src/services/discord/tmux_watcher/path_b_record.rs::persist_transcript` and `finalize_dispatch`, `src/services/discord/recovery_engine/analytics_transcript.rs::persist_recovered_transcript` | Path B blocks transcript writes on a native-held target. The approved S1 ID-less watcher work fallback stays available. Boot gives legacy restore only rows outside native custody. |

## TLC configurations

The original 27 configurations cover the reviewed S1 design. Four repair configurations exercise startup before the sessions map is populated and registry contention between prepare and cleanup. One more before configuration covers the channel session selector, which the bridge postlude wrote before native ownership skipped it; four fixed configurations also check `SelectorEventuallyStored` and `SelectorNotRevivedAfterClear`. The full list of expected violations is in `docs/statecharts/expected/input-single-path/NativeCompletionRecord.tsv`.

| Before suffix | Fixed suffix | Failure before |
|---|---|---|
| `Before` | `FixedNormal` | Recording progress |
| `BootEmptySessionMapBefore` | `FixedBootEmptySessionMap` | Transcript progress with no session map entry |
| `SelectorBefore` | `FixedNormal`, `FixedEmpty`, `FixedBootEmptySessionMap`, `FixedClearBeforeRecord` | Session selector progress: a fresh session's first native turn left the stored selector empty (#8261 regression) |
| `RegistryContendedBefore` | `FixedRegistryContended` | Transcript, scheduled and work progress while the registry is held |
| `CapturedBefore` | `FixedClearBeforeRecord` | Resurrection after clear |
| `EmptyGateBefore` | `FixedEmpty` | Scheduled completion progress |
| `ForeignBefore` | `FixedNormal` | Foreign body |
| `OrderingBefore`, `WatcherClearBefore` | `FixedNormal`, `FixedWatcherRace` | Cleanup before recording |
| `WatcherWorkBefore`, `WatcherCountBefore` | `FixedWatcherRace` | Foreign body or duplicate work completion |
| `GateAllBefore`, `NativeWithoutIdBefore` | `FixedNoDispatchId` | Work progress or duplicate work completion |
| `TwoLookupsBefore` | `FixedPromptOnlyId` | Work progress after a lost row ID |
| `SingleDecisionBefore`, `EarlyRetryBefore` | `FixedFirstMissLateHit` | Work progress after a late lookup hit |

`BaseFirstMissLateHit` confirms that the baseline completes work when its second lookup hits after the first miss.

## First input reactions (#8487)

The model starts with the first input's waiting reactions. The recording step can replace them with ✅ after a durable `Executed` result, an exact current inflight row, and a verified source read. Live and boot use the message ID and birth generation from that row. Boot registers the bot token before restore so the reconciler can reach Discord REST while the gateway is starting. Ordinary recording still runs on the same transcript, selector, scheduled-outcome and work-dispatch rules.

The existing orphan sweep lists prior-generation waiting views with a matching executed and cleaned-up native primary. Under each target lock it rechecks the view, mailbox, inflight, pending start, queue and unsettled native custody. An unreadable history snapshot defers cleanup. A registration that fails validation is logged and skipped while the sweep processes the remaining records. It removes ⏳ and 📬 with the saved identity. Successful removal retires the view, and a transient failure keeps it for retry. The deferral and resolution events carry Discord channel and message IDs for the E-50 comparison.

| First-input entry | Coordinate | Reaction effect |
|---|---|---|
| Intake applies waiting reactions | `src/services/discord/turn_view_reconciler/api.rs:11`, `src/services/discord/turn_view_reconciler/reaction_set.rs:3` | The pending or queued state owns the waiting reaction. |
| Bridge yields native custody | `src/services/discord/turn_bridge/mod.rs:670` | The native-owned turn bypasses the bridge's completion reaction. |
| Live native completion and durable live retry | `src/services/discord/turn_finalizer/native_supply.rs:312`, `src/services/discord/turn_finalizer/actor_state.rs:341` | The prepared settlement reaches the shared recorder before actor cleanup. |
| Bulk boot restore | `src/services/discord/runtime_bootstrap.rs:307`, `src/services/discord/runtime_bootstrap.rs:312`, `src/services/discord/turn_finalizer/native_restore.rs:423` | REST is available before the restored settlement reaches the shared recorder. |
| Late boot result and saved boot retry | `src/services/discord/turn_finalizer/native_supply.rs:331`, `src/services/discord/turn_finalizer/native_restore.rs:106`, `src/services/discord/turn_finalizer/native_restore.rs:215` | Both enter the same recording step. |
| Shared native completion | `src/services/discord/turn_finalizer/native_completion.rs:22`, `:74`, `src/services/discord/outbound/completed_turn_ledger/o_pending.rs:136` | The durable proof and current row authorize ✅ on the original message. |
| Bridge completion with O delivery | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:1027`, `src/services/discord/outbound/completed_turn_ledger/o_pending.rs:125` | The bridge still checks current O ownership before marking its input done. |
| Historical cleanup from the periodic placeholder sweep | `src/services/discord/placeholder_sweeper/tick.rs:93`, `src/services/discord/turn_view_reconciler/orphan_sweep/intake.rs:25`, `:191` | Rechecks custody under the target lock before removing old waiting reactions. An unchanged deferral reason can be logged again after five minutes. |

| TLA+ transition | Code coordinate |
|---|---|
| `Init` | `src/services/discord/turn_view_reconciler/api.rs:11`, `src/services/discord/turn_view_reconciler/reaction_set.rs:3` |
| `Commit` | `src/services/discord/turn_finalizer/terminal_handler.rs:703`, `src/services/discord/turn_finalizer/native_supply.rs:341` |
| `AdjacentClear` | `src/services/discord/commands/control/clear_teardown/execution_cleanup.rs:481` |
| `WatcherClear` | `src/services/discord/tmux_watcher/terminal_commit_epilogue.rs:326` |
| `WatcherCompleteWork` | `src/services/discord/tmux_watcher/path_b_record.rs:237` |
| `Record` | `src/services/discord/turn_finalizer/actor_state.rs:348`, `src/services/discord/turn_finalizer/native_restore.rs:235`, `src/services/discord/turn_finalizer/native_completion.rs:74` |
| `DeleteRow` | `src/services/discord/turn_finalizer/terminal_handler.rs:806`, `src/services/discord/turn_finalizer/native_restore.rs:339` |
| `Ack` | `src/services/discord/turn_finalizer/terminal_handler.rs:819`, `src/services/discord/turn_finalizer/native_restore.rs:356` |
| `Crash` | Process interruption at the durable boundary in `src/services/discord/turn_finalizer/terminal_handler.rs:703` or between the row CAS at `:806` and cleanup ack at `:819`. |
| `Boot` | `src/services/discord/runtime_bootstrap.rs:312`, `src/services/discord/turn_finalizer/native_restore.rs:423` |
| `HoldRegistry` | The competing registry write is represented by the lock fixture in `src/services/discord/turn_finalizer/native_completion_hook_test_support.rs:8`. |
| `ReleaseRegistry` | The held-lock test scope ends in `src/services/discord/turn_finalizer/native_completion.rs:41` and cleanup rechecks through `src/services/tui_input/human_frame/history/v2/native_control.rs:95`. |
| `ListResidue` | `src/services/tui_input/human_frame/history/v2/native_delivery.rs:79`, `src/services/discord/turn_view_reconciler/orphan_sweep/intake.rs:81` |
| `ClearResidue` | `src/services/discord/turn_view_reconciler/orphan_sweep/intake.rs:114`, `:234`, `:254`, `:277`. The custody recheck skips a not-sent copy in the settled generation at `:323`. |

| Before suffix | Fixed suffix | Checked reaction rule |
|---|---|---|
| `InputReactionLiveBefore` | `FixedNormal` | A proven first input eventually has ✅. |
| `InputReactionBootBefore` | `FixedBootEmptySessionMap` | Boot satisfies the same rule with an empty session map. |
| `IntakeResidueBefore` | `FixedIntakeResidue` | The listed, settled first input eventually loses its waiting reactions. |
| | `FixedHeldIntakeResidue`, `FixedUnreadableIntakeResidue` | Ownership or an unreadable V2 recheck preserves the waiting view. |
| `NotSentCopyHoldsBefore` | `FixedNotSentCopyIntakeResidue` | A not-sent copy in the settled generation never acks cleanup, so it no longer holds the residue (#8487). |
| | `FixedCancelled`, `FixedFollower`, `FixedClearBeforeRecord`, `FixedUnreadable`, `FixedForeignInputSource` | ✅ requires execution of the exact current first input. |

## Classifier opener evidence (#8748)

A classifier termination needs a parent system refusal and the exact open UUID. A task opener additionally needs a complete task notification, Claude's meta/origin markers and the same transcript session. It cannot displace an already open turn. The O replay's source and durable binding do not depend on a native actor; they do not create a native registration, receipt, or lease. A registered result still needs the authenticated P4 source, membership and primary ticket before any P5 effects.

| Model transition | Entry point and evidence |
|---|---|
| `ClassifierOwn`, `ClassifierTerminalRow` | Claude opener and refusal parsing: `src/services/tui_turn_state/completion_scan.rs:207–357`; runtime stream: `src/services/session_backend/stream_line.rs` (`process_stream_line_with_body_policy`); Herdr terminal decision: `src/services/claude/herdr_turn.rs:895`. `herdr_turn/live_reader.rs::read_to_provider_terminal` uses the opened descriptor and the submitted input's byte floor; `herdr_turn/terminal_replay.rs::replay_bound_herdr_turn` accepts the same known session and floor. Admission passes the verified source session and stored input floor from `src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs:117,338,386`. An unseen boundary or an unbound session guess cannot prove a meta prompt opened its own turn. |
| `PublishClassifierNotice`, `ReplayClassifier` | O derives the notice alone at `src/services/tui_o/writer/pieces.rs:508` using the source and matched durable binding sequence/nonce. `src/services/tui_o/writer/rotation/owe.rs:90,167` derives the task-only witness from one execution in the binding history; a reused file with ambiguous ownership or a physical EOF fragment supplies no such witness. The existing UUID notice key and seal own replay deduplication. |
| `Proof`, `Commit` | `src/services/tui_o/writer/input_facts.rs:752` and `src/services/tui_o/writer/input_facts/native.rs:375,445` use complete records. `src/services/tui_o/writer/input_facts/native/receipt.rs:104,142` requires an independent opener, unique exact primary, matching source/execution, offset and frame hash; the established Registry receipt still requires the key witness. `src/services/tui_o/writer/input_facts/native/projection/fold.rs:202,243` uses the exact committed row, never a nearby command. |
| `CloseClassifierView`, `CommitClassifierReceipt` | The dormant P5 consumer in `src/services/discord/turn_finalizer/native_effects.rs:45,182,256` rechecks the same file and complete closer range. A task needs the exact row episode, generation, turn nonce and execution nonce. It does not enable the P5 worker; `src/services/tui_o/writer/input_facts/native.rs:296` keeps task-opener evidence out of the generic settlement offer. The same source's classifier-only idle edge does not authorize the generic idle handoff for an older foreign barrier. |
| `ClassifierQueueEligible`, `AdmitClassifierNext` | P5's existing effect sequencing and queue predicate remain the authority in `src/services/turn_orchestrator/native_settlement/effects.rs`. A status-only notice without an existing ticket cannot enter that path. |
| Hold, malformed, foreign, and stop paths | A typed foreign barrier, isolated queue, incomplete row, interrupt, raw EOF, stop, and clear retain their existing gates. The classifier refusal does not become a raw EOF proof or an Executed completion. |
