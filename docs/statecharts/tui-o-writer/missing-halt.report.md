# Missing-source host retry

Code baseline: `b6d8a728d88f2218fc0815a6f8159d12d704dd05`; fixed behavior is the accompanying F1 implementation. F1 Rust/PG evidence is in the lane's `report-2.md`; F2's final SHA, real Herdr/PG evidence and mutations are in `report-3.md`. The orphan extension also models F2 retirement and its conditional recovery through a subsequent normal input.

The baseline counterexample is Booting → Halted → Ended (claim returned) → Booting with no new evidence. `writer/host.rs` returns from `Hosted::serve` after a permanent halt; `start_managed` releases the settled claim; `discord/runtime_bootstrap/owner_cleanup.rs::refresh_writers` calls the host again. In the fixed path the actor and any POST have already joined, readiness and the halt alarm remain closed, and the existing host waits with the same claim. The owner refresh skips that claim.

`otherPaneLive` models a provider that is alive in another pane while the persisted row still names an orphan pane. Neither its presence nor repeated observations alter this source's evidence. Both Unknown and Present initial classifications are explored. A refused reset, publication revision, repeated same identity, and passage of time are stuttering steps, not wake authority.

| Configuration | Expected violation |
|---|---|
| Before / NoHold | `NoUnchangedReboot` |
| Fixed | none; unchanged Missing stays held |
| Source / Presence / Nonce / Binding | none; one new stable identity is consumed by one restart |
| Early | none; source recovers before the halt waiter starts |
| Metadata | none; an I/O failure after fresh evidence delays the actor until a current observation is readable |
| NoWake | `EvidenceResumes` |

The checker matches the full violation set for all ten F1 configurations. `NoUnchangedReboot` bounds starts by evidence count; `HeldOwnsClaim` and `HaltVisible` keep admission closed; `RetiredCannotBoot` preserves execution retirement; `EvidenceResumes` requires eventual consumption of new evidence unless stopped. Source validity and provider publication are external inputs. Empty binding reads and repeated publications stutter without a new durable identity. Weak fairness applies to the actor/host actions, including wake. The Metadata case assumes its read outage eventually recovers; no evidence arrival or provider exit is forced. Rust can remember the wake identity while opening the store; the model counts its consumption at the next actor start.

`Observation::starting` snapshots the producer and durable binding before each actor start. `Observation::resume` compares that start's evidence after join, including an immediate exact-path check. Presence compares only Absent/Present/Unknown; only a new nonempty nonce changes incarnation. Binding compares source identity plus execution nonce, ignoring seq and timestamps after validating ordered channel/provider rows. The claim retains consumed identities across starts and preserves them through failed or empty reads. A Missing retry waits for readable current metadata before spawning; only that fresh sample supplies absence. Read errors do not count as a changed publication. The existing actor still validates reopened identity and prefix bytes.

The [before chart](missing-halt-before.chart.mmd) and [fixed chart](missing-halt.chart.mmd) are concise hand-authored projections of the checked transitions, with labels supplied by `missing-halt.view.mjs`; they are not renderer-generated reachability dumps. The optional statechart renderer is unavailable on this lane. The repository's documented plain TLC checker is used:

```sh
TLA2TOOLS=/home/example/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/usr/bin/java \
  python3 scripts/ci/statecharts_tlc.py --root <scoped-model-root>
```

The final scoped root contains this model, its twelve configs (ten F1 and two orphan configs), and their exact `expected.tsv` rows. A final scoped run checks the committed copies. This does not claim the unrelated repository-wide models ran. Raw F1 output is retained under the lane's `logs/tag2/`; the final twelve-config check and direct orphan traces are under `logs/tag3/`.

The F1 submodel abstracts one external evidence change, one process and one claim. It does not prove disk prefix verification, OS liveness, PG publication/CAS races, gate acquisition, source selection across panes, or delivery. Actual PG tests exercise production host and owner-refresh entry points; compiled Rust mutations remove suppression and remove wake observation. Store I/O and non-Missing anomalies retain their existing behavior. These writer actions introduce no row retirement, deletion, kill, lease, body owner, or delivery path. The separate orphan retirement extension is described below.


The orphan extension adds two configurations. `OrphanBefore` holds the old Bound row and Unknown presence forever, violating `OrphanRecovers`; `OrphanFixed` retires the old row, publishes absence only after the existing HerdrRetired conditions pass, accepts one subsequent normal input as a new managed execution, and attaches its own source. The writer consumes presence/nonce/source evidence through F1. No action adopts the unrelated live pane or its transcript. Row retirement is separate from the writer execution retirement represented by `retired`.

`RetireOrphan` abstracts the completed six-stage proof, common lease/fence, final current/quiet checks and exact CAS; it does not independently prove OS or PG atomicity. `PresenceRecovery` is conditional on the existing absence checks and a current publication; fairness in this positive fixture assumes those checks become eligible. `NormalInput` represents an explicit subsequent input, not an autonomous launch by the recovery pass. Actual PG/Herdr tests and the two mutations exercise these boundaries outside the model. Retired alone does not imply absence, writer wake, or Discord delivery.

## #8660 bounded restart and fresh input

`CycleSpec` models the current host loop. The earlier configurations retain their historical trace expectations. `WriterMissingHaltCycle.cfg` checks a single actor per claim, one restart per halt reason, exactly one notice for each isolated halt incident, zero resends of an unknown POST, preservation of an unread-tail halt, and ownership at fresh start and POST. `WriterMissingHaltCycleProgress.cfg` checks that a verified new input can create a fresh execution while the old actor has ended and that its output eventually posts once. It assumes a local owner, a valid fresh-start proof, a successor binding, and readable recovery. Source validity and retention remain external to the model.

A claim stays reserved while the host checks the joined actor's ledger, waits for evidence, or holds publication after a failed retry. The existing sessionless runtime-loss release remains available on the initial halt after clean replay. On Missing, the host first replays to check whether a fresh start can safely be considered, then replays again after fresh source evidence. Transient I/O keeps the existing backoff for opening the ledger. Only an actual actor restart consumes the retry, which lasts for the claim. An open `Prepared` that survives exact unsent withdrawal blocks automatic restart and fresh admission. The alarm router holds one notification slot for each halt incident. The slot covers the failed restart attempts and is released when a restarted writer has restored its sources; `writer-retry-reason.report.md` describes the notice rule.

### Model transitions

| Transition | Code coordinates and operation |
|---|---|
| `CycleInit` | `src/services/tui_o/writer/host/managed_start.rs:5`, `src/services/tui_o/writer/host.rs:224` and `:686` acquire the claim and start its first actor. |
| `CycleHalt` | `src/services/tui_o/writer/deliver.rs:415`, `src/services/tui_o/writer/host.rs:781` and `src/services/tui_o/writer/host/restart.rs:25` latch the stop and join before the host continues. `raise_at` and `NotificationAttempt::begin` in `src/services/tui_o/alarm.rs` send at most one notice per incident. |
| `CheckLedger` | `src/services/tui_o/writer/host/restart.rs:45`, `:110`, `:118` and `:132` replay the ledger, withhold an unknown POST, or keep the claim with no actor after the retry. `src/services/tui_o/writer/rotation/readers.rs:145` and `:282` retain source validation. |
| `FreshStart` | `src/services/tui_o/writer/host/fresh_input.rs:7` checks live ownership and the halted host's fresh permission. `src/services/tui_o/cutover/intake_route/input.rs:104` checks provider, turn policy and fresh evidence. The tmux and Herdr effect boundaries are listed below. |
| `ConfirmEvidence` | `src/services/tui_o/writer/host/missing.rs:31` and `:74` check fresh producer and durable binding observations or the returned source. `src/services/tui_o/writer/host/restart.rs:146` waits for transient I/O recovery. |
| `ReplayLedger` | `src/services/tui_o/writer/host/restart.rs:65`, `:118` and `:156` reopen the journal through `src/services/tui_o/writer/host/recover.rs:47`. |
| `RestartClaimed` | `src/services/tui_o/writer/host/restart.rs:85` waits for ownership and consumes the retry. `src/services/tui_o/writer/host.rs:686` starts the new actor under the same claim. |
| `RestoreReady` | `src/services/tui_o/writer/actor/publishing.rs:181` restores sources, and `:218` clears the halt. `src/services/tui_o/writer/host.rs:796` publishes owned readiness. |
| `PublishOnce` | `src/services/tui_o/writer/deliver.rs:546` admits the HTTP effect under the ownership gate. `:703` reconciles an open result from history and keeps it out of automatic resend. |
| `LoseOwnership` | `src/services/tui_o/channel_policy.rs:563` closes the obsolete execution gate. `src/services/tui_o/ownership.rs:129` and `:165` implement the loss and effect checks. |
| `StopHost` | `src/services/tui_o/writer/host.rs:530` and `:815` signal stop and join. `src/services/tui_o/writer/host/managed_start.rs:85` and `:92` stop on retirement and release a settled claim. |
| Stuttering | `src/services/tui_o/writer/host/missing.rs:125` polls without new evidence. `src/services/tui_o/writer/host/restart.rs:115` sleeps until explicit stop while quarantined. |

| Historical transition | Current code coordinate or historical abstraction |
|---|---|
| `Halt`, `Run` | `src/services/tui_o/writer/actor/publishing.rs:205` and `:218` record restore failure or completed restoration. |
| `Hold`, `End`, `Boot` | `src/services/tui_o/writer/host/restart.rs:55` retains the host for a Missing halt. The historical release-and-reclaim trace uses `src/services/tui_o/writer/host/managed_start.rs:92` and `src/services/discord/runtime_bootstrap/owner_cleanup.rs:103`. |
| `Wake`, `NewEvidence`, `OtherPane` | `src/services/tui_o/writer/host/missing.rs:74` compares identities for the selected channel and source. The same claim restarts through `src/services/tui_o/writer/host/restart.rs:85`. |
| `Retire` | `src/services/tui_o/writer/host/managed_start.rs:85` retires the execution claim. |
| `ReadFailure`, `ReadRecovery` | `src/services/tui_o/writer/host/missing.rs:31` waits for a current readable producer and binding before starting. |
| `RetireOrphan`, `PresenceRecovery` | `src/services/discord/herdr_terminate/root_replaced.rs:353` recovers retired execution. `src/services/discord/turn_presence/activity/unbound/live.rs` maps exact absence to its published observation. |
| `NormalInput`, `AttachNewSource` | `src/services/turn_host.rs:491` checks the retired execution's launch and `src/services/tui_o/writer/host/missing.rs:96` observes its durable binding. |
| `Rest` | `src/services/tui_o/writer/host/missing.rs:125` leaves claim and evidence unchanged while waiting. |

### Entry points

| Surface | Entry and recheck |
|---|---|
| Live Discord input | `src/services/discord/router/intake_dispatch/writer_hold.rs:10` checks remote ownership before custody. `:26` uses the fresh-aware route. |
| Forwarded placement | `src/services/cluster/intake_router_hook/o_input.rs:12` calls text placement. `src/services/tui_o/cutover/intake_route/input.rs:26` resolves children and `src/services/tui_o/cutover.rs:369` checks placement ownership. |
| Queued and restored input | `src/services/discord/router/intake_dispatch/boot_custody.rs:39` checks the writer route before local start. `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:220` and `:1094` recheck readiness when rearming a held front. |
| Intake worker claim | `src/services/cluster/intake_worker.rs:305` filters discovery. `:352` and `:422` call `src/services/cluster/intake_worker/o_input.rs:6` at preaccept and final acceptance. The route rechecks SQL claim identity, child policy and fresh admission. |
| Writer claim | `src/services/discord/runtime_bootstrap/o_writer_host.rs:524`, `:834` and `:856` cover gateway boot, execution-owner boot, and refresh. They reach `src/services/tui_o/writer/host/managed_start.rs:5` and `src/services/tui_o/writer/host.rs:224`. |
| tmux fresh start | [T3 이전 fresh admission](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/tui_prompt_dedupe/runtime_binding/codex_policy/fresh_admission.rs#L63) observes exact absence or clear. [T3 이전 absence launch](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/codex/absence_launch.rs#L359) and `:373` recheck absence and writer ownership at the existing create boundary. |
| Herdr fresh start | `src/services/turn_host.rs:304`, `:435`, `:491` and `:574` cover preflight, plan, bootstrap eligibility, and the held-front watch. `src/services/codex/herdr_turn.rs:253` rechecks vacancy and writer ownership at the existing launch fence. |
| Actor exit | `src/services/tui_o/writer/host.rs:781` joins normal exit, closed readiness, ownership-watch closure, and explicit stop. Abnormal join preserves the claim there. `src/services/tui_o/writer/host/restart.rs:25` consumes the joined stop cause. |

### Launch admission dependency direction

The module-layer audit against `4ce8652b89` identified these four paths. The provider adapter now calls the launch admission contract in `src/services/codex/fresh_start.rs:1`. The O policy installs the checks in `src/services/tui_o/writer/host.rs:395` before publishing boot policy or process readiness.

| Audit ID prefix | Former dependency | Location after the change |
|---|---|---|
| `5fdb65a108f2` | `codex::absence_launch` → `tui_o::cutover::intake_route::input` | The tmux check observes Codex channel selection in `tui_o::writer::host::install_fresh_start_checks`. |
| `ab8c9008d193` | `codex::absence_launch` → `tui_o::writer::host` | The same tmux check reads current writer readiness in the host. |
| `ebbc2c398fc6` | `codex::absence_launch` → `turn_host` | The tmux create boundary calls `codex::fresh_start::tmux_writer_refusal`. |
| `b82c5ecb6643` | `codex::herdr_turn` → `turn_host` | The Herdr launch fence and turn planner share `codex::fresh_start::writer_refusal`. |

## #9299 fixed Claude source loss

A verified fresh successor now authorizes retiring the old, exactly missing cursor under the same writer claim. The replayed ledger must have no unresolved POST; a known unread tail still prevents retirement. The old cursor's retained spool and ledger remain readable, including after a restart. Producer presence changes or a Pending hook alone do not authorize this retirement.

The existing cycle configurations now also check `MissingCursorNeedsSuccessor` and `DurableFreshResume`. The first requires the bound replacement and fresh admission before cursor retirement. The second prevents the new actor from reopening a known-missing retired input dependency. `OwnerOnlyEffects` covers the retirement. The model treats proof of file identity, channel and pane as external facts, and Rust checks them at the store and bind boundaries.

TLC passed all 14 WriterMissingHalt configurations with their existing expected failures. Removing only the restart prerequisite broke `DurableFreshResume`; removing only the verified-successor prerequisite broke `MissingCursorNeedsSuccessor`.

## #9559 Dormant Claude source cleanup

For a verified Claude Herdr pin, `WriterMissingHaltDormant.cfg` checks an alternative to the successor path. A missing file, an absent producer, a readable binding history with no successor, and a settled ledger with no unread tail allow the host to retire the cursor and resume under its original claim without starting another session. Pending, unreadable and bound successors do not take this transition. The existing #9299 configurations still require their verified replacement.

`DormantRetirementSafe` guards retirement; `DormantResumes` requires readiness without a POST. The model treats the metadata, binding log and producer sample as stable inputs. In Rust, `ClaudeMissing::retire` checks ownership, file absence, binding history and settlement again under source authority. Disabling dormant cleanup violated progress; dropping either the binding or the producer guard violated safety. Scoped TLC matched all 15 expected configurations. These checks do not measure live channel recovery or exercise PostgreSQL.

The runtime loss path now keeps the missing-writer launch claim private until the first stable observation rules out dormant cleanup. Once the host publishes this claim for a successor, it cannot switch to dormant retirement on a later retry. In the dormant case the host retires the cursor before restarting the actor; queued input waits for normal readiness. The PG regression checks both placement and claimed input while the producer sample is in flight and again after the actor resumes.

`WriterMissingHaltDormantRace.cfg` checks admission and retirement with concurrent fresh launch, owner loss and host stop. The progress configuration keeps the owner stable. Allowing early publication in the race model violates `DormantAdmissionSafe` and permits a fresh start before cursor retirement, violating `DormantRetirementSafe`. Scoped TLC matched all 16 expected configurations, including the existing counterexamples.
