# Stale Herdr turn release and admission receipts
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end/owner.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end_live.rs src/services/discord/recovery_engine/herdr_stale_turn.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/o_delivery_progress.rs src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/router/intake_gate/stale_turn.rs -->

Baseline code SHA `d2123a75c29ca4239695869ba513685098b22a80`. The baseline uses `admin_host_guard::turn_release_refusal` for both intake gates and drains the oldest V2 receipts without checking custody.

`hosted-cleanup` models destructive hosted-session cleanup, and `input-single-path/HerdrWatcherCompletion` models the normal watcher terminal. This model covers the intake fallback when that terminal does not release the mailbox and the independent commit-time receipt eviction. `Cap` abstracts the receipt at the oldest end of the 256-entry budget. A retained attempt represents late confirmation of its original delivery. Session replacement and process restore remove the observed proof's authority. Boot row recovery has its own owner in production, and the model's restore transition represents a fresh reading, without asserting that intake can reclaim a prior-generation row.

| Configuration | Result | Counterexample or checked property |
|---|---|---|
| `StaleTurnBefore.cfg` | Expected RED | `VerifiedHoldReleases`. Same execution closes, then the old host gate refuses and the queued original stays held. |
| `StaleTurnReceiptBefore.cfg` | Expected RED | `CustodyReceipt`. The oldest receipt disappears while its original is queued or retained. |
| `StaleTurnAfter.cfg` | GREEN | The verified current turn releases, an owned receipt survives overflow and the input delivers once. |
| `StaleTurnReplacement.cfg` | GREEN | Busy, unreadable and replaced executions retain the mailbox. Restore invalidates the pre-boot proof. |

The two review configurations model gaps present at `dd967f317eec1d923456fac052d2506619a81d19`. `StaleTurnScreenGate.cfg` reproduces the `VerifiedHoldReleases` violation for a finished turn with an unreadable or unclassified screen. `StaleTurnUnlinkedCap.cfg` reproduces the `CustodyReceipt` violation for an older partial ticket whose whole-input digest cannot match its remaining member. The GREEN configuration admits all three screen states and protects the ambiguously linked ticket while the owner still holds input.

The six model configurations matched their registered expectations in GCP job `i8905-review-rg` at `f2eb040a4da405cc9d29a78585eb6ae19358541b` (`STEP=tlc STEP_RC=0`). A targeted TLC rerun alongside code SHA `256aca63ef07f38934b20d505f2461bc891f4586` also matched 6/6 expectations in 5.5 seconds. The model abstracts provider-specific records as completion of the pinned turn. The Rust regression exercises the Codex rollout evidence for that transition.

The model's `Observe` step fires as soon as the pinned execution closes, with no age wait. Code at `2c275a0a0b9deb828de98ce2e3988b1e4dec0f33` diverged from it in two ways. Intake asked the legacy tmux guard before the hosted proof, so every input that arrived during a live Herdr turn logged a legacy-host refusal. The hosted proof also waited until the inflight row was older than the 300-second legacy staleness window. Now a row with saved hosted start evidence goes only to the hosted proof at `thread_guard_release_stale_thread` in `src/services/discord/router/intake_gate/stale_turn.rs`. The proof at `src/services/discord/recovery_engine/herdr_stale_turn.rs:23` does not use the row's age. Intake leaves rows without hosted start evidence in place. `idle_herdr_turn_releases_before_its_row_goes_stale_pg` is the matching regression.

The product confirmation uses the saved turn nonce and source file identity, an exact hosted row and matching runtime generation, and the current server's verified provider process. The normal finalizer persists the terminal receipt and releases its captured mailbox episode. For V2, durable queued and retained originals protect their admission receipts. Settled or withdrawn entries can be evicted from the admission cache while their existing bind or withdrawal deadlines continue to apply.

The Claude and Codex intake regressions seed an aged inflight row with the execution ID and nonce, turn nonce, and source identity and offset. The Claude row also carries its submission time. The Codex fixture launches and binds a provider through the Herdr socket and PostgreSQL before seeding the stale episode. Its earlier and foreign completions leave the mailbox active until the pinned rollout turn completes. These regressions exercise the consumer of durable start evidence.

## State production and consumption

| State | Entry points and authority |
|---|---|
| Turn start and pinned source | Claude captures its transcript boundary in `src/services/claude/herdr_turn/first_input.rs:280`. Codex records the fresh or resumed rollout start in `observe` in `src/services/codex/herdr_turn/first_input.rs` and the warm follow-up boundary in `src/services/codex/herdr_turn.rs:752`. The sink persists the evidence for the matching turn nonce at `src/services/discord/inflight/herdr_turn_evidence.rs:33`. |
| Current-generation stale turn | The thread admission and queue cleanup entries meet at `thread_guard_release_stale_thread` in `src/services/discord/router/intake_gate/stale_turn.rs`. The live row pass also calls the shared release from `src/services/discord/recovery_engine/herdr_row_end_live.rs:31` when a queued input is waiting. |
| Provider completion | The saved source is replayed by `src/services/claude/herdr_turn/terminal_replay.rs:70` or `src/services/codex_tui/rollout_tail/parser/herdr_replay.rs:26`. The common consumer rechecks the canonical hosted observation, provider process, file identity and mailbox actor in `src/services/discord/recovery_engine/herdr_stale_turn.rs:30`. It checks O's durable delivery position through `src/services/discord/recovery_engine/o_delivery_progress.rs:14` when an unsettled reply has output, then submits completion through `src/services/discord/turn_finalizer.rs:425`. |
| Boot and incarnation | `src/services/discord/recovery_engine/restore_inflight.rs:111` dispatches restoration. The prior-generation and replaced-server holds are owned by `src/services/discord/recovery_engine/herdr_row_end/owner.rs:28` and `src/services/discord/recovery_engine/herdr_row_end/owner.rs:79`. The row pass starts at `src/services/discord/recovery_engine/herdr_row_end.rs:118`, and its previous-generation idle read uses composer evidence at `src/services/discord/recovery_engine/herdr_row_end.rs:610`. |
| Receipt custody | The ticket admission entry is `src/services/turn_orchestrator/queued_head/v2/source_admission.rs:847`. Adoption decodes durable custody through `src/services/turn_orchestrator/queued_head/v2.rs:218` and `src/services/turn_orchestrator/queued_head/v2/sources.rs:75`. V2 commit applies the cap at `src/services/turn_orchestrator/queued_head/v2/commit.rs:20`, with queued, retained, and partially linked originals considered by `src/services/turn_orchestrator/queued_head/v2/commit.rs:182`. |

## Adjacent controls

| Entry | Authority |
|---|---|
| Queued cancel | `src/services/discord/commands/control.rs` `cmd_cancel_queued` routes to the V2 queue cancellation at `src/services/turn_orchestrator/queued_head/v2/control.rs:197`. It acts on queued custody. |
| User cancel and agent stop | `src/services/discord/commands/stop.rs:116` and `src/services/discord/commands/stop.rs:137` select the live holder. Judged stop starts at `src/services/discord/turn_stop/judged_stop.rs:300`. A preexisting native settlement holds its row through `src/services/discord/turn_finalizer/native_prepare.rs:286`. |
| Slash and text stop | `src/services/discord/commands/control.rs` (`cmd_stop`), `src/services/discord/commands/text_commands.rs:65`, and `src/services/discord/commands/stop.rs:101` reach the judged-stop contract. |
| Clear | `src/services/discord/commands/control.rs` reaches the scoped clear at `src/services/discord/commands/control.rs:625`, with Herdr recovery in `src/services/discord/commands/control/herdr_recovery.rs:22` and released-turn stopping in `src/services/discord/commands/control/clear_teardown.rs:292`. |
| Terminate and replaced root | `src/services/discord/herdr_terminate/http_force.rs:19` and `src/services/discord/herdr_terminate.rs:368` own explicit termination. The stale-turn path uses only the canonical read in `src/services/discord/herdr_terminate/root_replaced.rs:269`. |

## Input writers and owners

| Input | Writer and owner |
|---|---|
| Managed Discord input | Queue intake hands the original to the V2 owner at `src/services/discord/queue_io/input_owner/admission.rs:47`. The provider's Herdr dispatch at `src/services/discord/router/message_handler/provider_dispatch.rs:588` writes the managed prompt. The mailbox actor owns the turn and its nonce. |
| Direct TUI input | The operator writes in the provider's pane. The prompt relay at `src/services/discord/tui_prompt_relay/synthetic_start.rs` coordinates external episodes. The stale proof is scoped to managed episodes. |
| Pending or unconfirmed input | Queued and retained originals stay in V2 custody through restore and late confirmation. The provider transcript is evidence for a turn. The finalizer owns the captured mailbox transition, and the O writer owns delivery progress for an O-owned reply. |

## Host contract

| Host | `InteractiveSessionHost::verify_stale_turn_execution` |
|---|---|
| Registered Herdr | `src/services/session_host/herdr_registry.rs:114` asks the target to verify the pinned provider process on the current server after the registry validates the host marker and stored location. |
| Legacy tmux | [T3 이전 tmux host](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/session_host/tmux_host.rs#L203) inherits the conservative default from `src/services/session_host/traits.rs:73`. Legacy stale-turn admission uses its existing gate. |
| Process and unconfigured Herdr | [Process host L21](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/src/services/session_host/process_host.rs#L21) and [`UnconfiguredHerdrHost`](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/src/services/session_host/herdr_host.rs#L354) inherited the same default until #7583 removed both. |

## Execution evidence

GCP job `i8905-review-rg` at `f2eb040a4da405cc9d29a78585eb6ae19358541b` passed workspace test compilation, 26 intake and admin tests, and 14 queue admission tests. The review-before replays of `stale_herdr_turn_releases_only_after_the_pinned_turn_closes_pg` and `receipt_cap_keeps_a_partitioned_ticket_from_an_older_snapshot` failed at the expected assertions with cargo exit 101, and both passed in their GREEN suites.

For `stale_codex_herdr_turn_releases_only_after_its_own_rollout_completion_pg`, GCP job `i8905-sfx-codex-stale-red` restored the two product files from `b063fbc2e48c633e32ca501f9a2871cf5c73b7d8` while retaining the regression. The test failed at the assertion that the pinned turn's completion releases the mailbox (cargo exit 101, `STEP=codex-stale-red STEP_RC=0`). GCP job `i8905-sfx-codex-stale-green` compiled workspace tests and passed the regression 1/1 on `bb79de12c778f436f1052d96f3a1b1dd11521b8b`.

WSL test instance evidence is **W2(#8894) 차단**.
