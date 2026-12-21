# Change Surfaces
<!-- doc-path-refs: removed src/services/discord/health/relay_auto_heal.rs src/services/discord/health/stall_liveness.rs src/services/discord/inflight/clear_store/abandon.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/completion_delivery.rs src/services/discord/recovery_engine/manual_rebind/adoption.rs src/services/discord/recovery_engine/manual_rebind/codex_tui_replay.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/episode_handoff.rs src/services/discord/recovery_engine/manual_rebind/mod.rs src/services/discord/recovery_engine/manual_rebind/test_barriers.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/watcher_claim.rs src/services/discord/recovery_engine/rebind_runtime.rs src/services/discord/recovery_engine/rebind_runtime/codex_relay_generation.rs -->

Session watchers retain turn ownership, host reconciliation and mailbox wakeups. The former card and dispatch callbacks were removed in #8466 and #8705.

> Source: [`docs/agent-maintenance/index.md`](index.md). For every "where do I
> add this?" question, consult this page first. The giant-file list is the
> auto-generated inventory in `docs/generated/module-inventory.md` and the
> owner/deadline registry in `docs/generated/giant-file-registry.md`. Both are
> untracked checkout-local views: build them with
> `python3 scripts/generate_inventory_docs.py` (see
> [`docs/generated/README.md`](../generated/README.md)). The rows below project
> the operational meaning of each entry.
>
> Last refreshed: 2026-12-22 (against #8705 T3 managed session host retirement).
>
> 2026-09-02 (#5679 transport extraction and ghost freeze removal)
>
> — the dead-tmux tail drain in `tmux.rs`
> (`drain_missing_inflight_dead_tmux_tail_to_eof`) now records itself in
> the delivery journal. That arm advances the relay frontier to EOF so it cannot
> strand behind a dead wrapper, but nothing is posted, so it emits `O`+`S` only —
> no attempt and no receipt — and is never counted as Delivered. Shadow
> instrumentation only: the drain's trigger conditions, offset authority and
> delivery behavior are unchanged, and no new coordinate field or
> migration-sensitive surface is added.
>
> Last refreshed: 2026-07-21 (against #4706 acceptance repair: structural lint allow baseline, giant-registry issue validation, and production-count sync).
>
> Last refreshed: 2026-07-30 (#4984 S1 records unintended cross-channel tmux
> watcher claims through the existing WARN-level `invariant_violation` event
> surface. Every cross-channel claim persists either an intended follow-up or an
> unintended-claim classification; intake and headless paths use live Discord
> parent context, while handoff and recovery paths derive parent candidates from
> persisted inflight identity. Claim, session-name, and delivery behavior remain
> unchanged).
>
> Last refreshed: 2026-07-29 (#4911/#4961 Phase A R9 — `tmux.rs` gains the
> generation-scoped `advance_watcher_confirmed_end_for_generation` used only by the
> guarded watcher/sink delivery funnel. The watcher surface's offset authority is
> unchanged in shape: raw monotonic-CAS advances remain for non-lease-governed
> committed paths, while lease-governed terminal deliveries capture their source
> identity before transport and advance only under the frontier mutation guard.
> No new coordinate field, no migration-sensitive surface added).
>
> PR #3456 dcserver-robustness: giant review-surface entries were reviewed after
> the reconcile row-allocation churn reduction and the OpenCode warm-server
> reuse/cancel recovery; no new logic added to either giant file, and the line
> deltas were bugfix-only. On top of #3358 round 2 — synthetic-inflight carry-forward now
> gated on same-generation evidence: `tmux.rs` re-exports the new
> `committed_frontier_for_current_generation` reader from [pre-T3 tmux session files](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_session_files.rs),
> which pairs the per-channel committed watermark with the `.generation` mtime
> wrapper-identity signal so a stale pre-restart frontier cannot clamp a
> freshly-reset synthetic forward — the content-skip guard;
> `tui_prompt_relay.rs::synthetic_start_offset_carry_forward` now takes
> `Option<u64>` where `None` means no clamp. On top of #3089 completion-footer
> slice — `tmux.rs` suppression exposure tests strip completion-only footer
> blocks so internal turns still delete cleanly; generated inventory includes
> `placeholder_live_events/completion_footer.rs`; on top of #3038 run_bot S5
> closing pass.

## Read This First

- Giant files have `>= 1000` **production** lines per
  `scripts/generate_inventory_docs.py`; whole `#[cfg(test)] mod` blocks are excluded
  from that classification. CI and prepush warn on raw growth, including comments,
  blank lines and tests, and on files newly reaching the production threshold.
  Warnings list the file and signed raw delta in logs, PR step summaries and
  `target/giant-file-progress/evidence.json`. Size references, owner/deadline/issue
  fields, registration and planning counts are advisory. Unreadable inputs,
  malformed documents and invalid Git provenance still fail measurement.
  Daily deadline reports also warn on partial planning coverage; unavailable
  inputs remain errors.
- Existing responsibilities may grow for bug fixes and clarification. Review a
  split when adding an independent responsibility; line counts alone neither
  require a split nor define completion. There is no numeric growth allowance.
  Giant entries below describe review surfaces, with the generated inventory
  providing current measurements. Retired registrations produce planning warnings.
- `do_not_edit_without_migration_plan` columns below mean: even though the
  file builds and runs, the scheduled migration owner will roll back ad-hoc
  additions. If you must change behaviour there, scope it to a single bugfix
  AND link the migration issue in the PR description.
  Giant classification alone does not impose a migration or extraction requirement.
- `active_callsite_coverage` only applies to surfaces with a parallel canonical
  path already implemented (e.g. Discord outbound v3). For pre-migration giant
  files (no canonical replacement yet), the column is `n/a`.
- **Size signals.** Regenerate `docs/generated/module-inventory.md` and
  `docs/generated/giant-file-registry.md` before using their measurements; both
  are gitignored checkout-local views. Crossing 1000 production lines warns and
  does not require registration, an admission event, or an extraction to pass CI.
  Namespace size findings are also warnings. The hotfile check warns on raw
  growth for every tracked file, including files below the production giant
  threshold. Operational guard checks and
  generated-source parsing retain their own failure contracts.

### CI lib-test identity

There is no checked-in lib-test manifest. Adding or renaming a Rust lib test needs only the
standard test attribute and a reachable `mod`: `rust_build` lists the compiled tests with nextest and
`scripts/ci/rust_test_sources.py compare` fails when the source walk and the list disagree. Deleting a
test or turning it `#[ignore]` needs an exact ID and kind row in
`scripts/ci/test-removal-justifications.txt`; `test_evidence` then audits that every planned test ran.

## Surface Map (by feature)

### `restart_shutdown_transport`

- canonical_modules: `services::discord::shared_state` owns `ShutdownReader`
  (`load` + `Clone` only; `RestartLifecycle::shutdown_reader` is its one
  constructor) and the seven `legacy_*` restart-flag writer adapters. Shutdown
  observers take a reader; the four `runtime_bootstrap` writers call an adapter.
- invariants: each adapter stores exactly the flags its original call site
  stored, in the same order and with the same `SeqCst` ordering.
- non_guarantees: #5485 S2a preserves behaviour and does NOT close #5485.
  `legacy_*` is convention, not owner enforcement — the raw fields stay
  `pub(in crate::services)` and ownerless rollback remains until S2b. Its only
  enforcement is `TransportLegacyInventoryTests` in
  `tests/test_intake_outbox_done_writer_call_sites.py` (#5485).

### `writer_gate_ci_wiring`

- canonical_modules: `scripts/check_writer_gate_ci_wiring.py` owns the exact
  aggregate-command inventory in `REQUIRED_INVOCATIONS`; its `CI_SCRIPT`
  constant points at `scripts/ci-script-checks.sh`. If the aggregate moves to a
  different script, update `CI_SCRIPT` as part of the same change.
- invariants: the seven command lines in `REQUIRED_INVOCATIONS` are pinned
  byte-for-byte as complete, unindented lines. Intentional spelling changes
  such as `"$PYTHON"` to `"${PYTHON}"`, line-continuation refactors, or trailing
  comments require synchronized updates to `REQUIRED_INVOCATIONS` and
  `tests/test_writer_gate_ci_wiring.py` fixtures. The external `Script checks runner`
  protection step pins those aggregate lines. The aggregate hardening and
  fast-wiring unittest lines inspect the external step. The static invocation
  chain ends if one diff removes that external step and both aggregate
  self-protection lines together; it does not extend to branch protection.
  Every `tests/test_*.py` and `scripts/**/test_*.py` file that defines a
  `unittest.TestCase` subclass must be named, as a dotted module or a path,
  outside comments in `scripts/ci-script-checks.sh`, `.github/workflows/*.yml`
  or `tests/*.sh`; there is no exception list.
- non_guarantees: the checker is not a shell parser. A required line kept at
  column zero inside an `if` or function still satisfies the textual contract,
  so unconditional execution is not established. The hardening guard owns the
  workflow execution contract; this checker only byte-pins its two assertion
  blocks. The test-module wiring check is a text match: a module named in an
  `echo`, or wired for one class only, counts as wired.
- tests: `tests/test_writer_gate_ci_wiring.py` builds temporary aggregate
  fixtures and requires a nonzero process exit for deletion of each aggregate
  self-protection line. `tests/test_fast_check_ci_wiring.py` mutation-tests the
  external workflow-step contract.
- related_issues: #5308.

### `script_checks_effective_execution_contract`

- canonical_modules: `scripts/check-ci-runner-hardening.sh` parses `.github/workflows/ci-pr.yml`,
  pins the calculated execution surface of the `jobs.scripts`
  writer-protection/aggregate pair, the nextest jobs (`rust_build`,
  `rust_tests`, `test_evidence`) and the `required_contexts` judge. The judge is
  one native job, `CI required`, the only branch-protection check. On every PR
  event it runs under `if: ${{ always() }}`, so a failed or cancelled need fails
  it instead of skipping it. Its judge step runs
  `scripts/ci/nextest_required.py required-gate` over `toJSON(needs)`; each of
  the contexts (`Fake Discord E2E`, `Lint`, `Script checks`, ...) is a sub-verdict printed with
  its evidence in the log and step summary, and any failed sub-verdict or
  unjudged need fails the job. The pin step first compares the SHA-256 of the
  judge and of the gate itself, then runs only the verified gate copy; its
  outcome feeds the `Script checks` and `relay-authority-contract` sub-verdicts,
  so a skipped or altered gate fails the job.
- fixed surfaces: the judge job's `name`, `needs`, job-level `if`, `runs-on`,
  `permissions`, checkout provenance, the pin step and the judge step are
  pinned by value and by source bytes. The hash normalises the verified pins
  and the exact registered shard block. YAML scalar tags and styles such as
  `!!str`, `no` or `010` stay in the comparison. Each extra shard job runs
  `./scripts/ci-script-checks.sh` exactly once with the `scripts` aggregate's
  effective execution and its own `SCRIPT_CHECK_SHARD`. Plain
  YAML-boolean-like job IDs fail closed, while quoted `"yes"` remains a valid
  string job ID. No other job or workflow may render `CI required`, no job may
  grant `checks: write` (or `write-all`), and no CI file may name the
  `check-runs` API.
  The wiring table below is the single statement of the recursive `needs`
  closure of the judge and of each member's `needs` and job-level `if`;
  `tests/test_fast_check_ci_wiring.py` requires it to equal `ci-pr.yml`
  exactly. The test expands `scripts_*` to every non-cargo shard registered in
  `scripts/ci/checks.d/` and checks each job separately. Every member must
  exist and omit `continue-on-error`. Changes to the closure require review.
  <!-- required-gate-wiring -->
  | job | needs | job-level `if` |
  |---|---|---|
  | `base_compare` | `changes`, `rust_build` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success' }}` |
  | `changes` | none | `${{ !github.event.pull_request.draft }}` |
  | `check_fast_cross_os` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true' }}` |
  | `check_fast_cross_os_targets` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true' }}` |
  | `dashboard` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && needs.changes.outputs.dashboard == 'true' }}` |
  | `fake_e2e` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && needs.changes.outputs.rust_tests == 'true' }}` |
  | `lint` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && (needs.changes.outputs.rust_or_policy == 'true' || needs.changes.outputs.relay_contract == 'true') }}` |
  | `pg15_owner_proof` | `changes`, `rust_build` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success' }}` |
  | `relay_authority_mutations` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.relay_authority_mutations == 'true' }}` |
  | `required_contexts` | `changes`, `rust_build`, `base_compare`, `rust_tests`, `test_non_lib`, `test_evidence`, `lint`, `scripts`, `scripts_*`, `dashboard`, `pg15_owner_proof`, `relay_authority_mutations`, `check_fast_cross_os`, `check_fast_cross_os_targets`, `fake_e2e` | `${{ always() }}` |
  | `rust_build` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() && needs.changes.outputs.rust_build == 'true' }}` |
  | `rust_scope` | `changes`, `rust_build` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success' && needs.rust_build.outputs.scope_workers != '[]' }}` |
  | `rust_tests` | `changes`, `rust_build`, `rust_scope` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success' && (needs.rust_scope.result == 'success' || (needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}` |
  | `scripts` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() }}` |
  | `scripts_*` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache != 'full' && !cancelled() }}` |
  | `test_evidence` | `changes`, `rust_build`, `rust_scope`, `rust_tests` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && !cancelled() }}` |
  | `test_non_lib` | `changes` | `${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && !cancelled() && needs.changes.outputs.rust_tests == 'true' }}` |
  <!-- /required-gate-wiring -->

- aggregate execution: the calculator records shell/working-directory
  candidates, environment scopes, `runs-on`, prior recognized file writes, and
  the selected effective values. The protection pair is fixed at indices
  `[9, 10]` with no interstitial step. Inventory drift reports expected and
  observed indices separately from other execution-surface failures.
- update procedure: an intentional edit of `scripts/ci/nextest_required.py`
  or of the gate makes the judge's `Script checks` and
  `relay-authority-contract` sub-verdicts fail until the matching `pin` line in
  the `required_contexts` pin step holds the new `shasum -a 256` digest. A gate edit that
  changes a pinned job also needs the in-gate semantic or source-range digest
  the failure message prints. Then rerun the gate and
  `python3 -m unittest tests.test_fast_check_ci_wiring`.
- tests: `tests/test_fast_check_ci_wiring.py` mutation-tests the judge surface,
  the closure `if`s, the required-check uniqueness rule and both digest
  backstops; `tests/test_nextest_required.py` drives `required-gate`;
  `tests/test_comment_only_ci_gate.py` replays the job-level `if` and the judge
  over simulated runs.
- threat model — not covered: branch protection and hosted-runner policy;
  compromise of the runner, checkout action, or hashing tool; a coordinated
  edit of repository-local guards and their pins; or successful-but-different
  execution outside the declared snapshots. The judge detects skipped, failed
  and cancelled upstream jobs; it cannot prove that an upstream success used
  the intended semantics. GitHub treats a condition-skipped required check as
  satisfied, so a PR that adds a skip condition to the judge job leaves no
  required job to run the gate; human review and branch protection own that
  trust decision.
- related_issues: #5308, #5321.

### `ci_failure_classification`

- canonical_modules: `scripts/ci/real-failure-predicate.sh` owns deterministic
  real-failure markers shared by `scripts/ci/infra-failure-rerun.sh` and
  `scripts/main-ci-triage.sh`; neither consumer may define a local override.
- invariants: a real-failure marker wins over mixed runner-termination noise;
  pure infrastructure termination remains eligible for the existing skip/rerun
  policy. Keep the shared predicate, both consumers, and
  `docs/ci/release-gates.md` synchronized.
- tests: both script self-tests are wired through `scripts/ci-script-checks.sh`;
  the rerun self-test sources triage in a separate process and exercises its
  effective predicate to catch wiring or override drift.
- related_issues: #3996, #5210.

### `provider_output_guard`

- canonical_modules:
  - `src/services/provider_output_guard.rs` — pure, provider-aware,
    Markdown-aware whole-response classifier (`Clean` / `Hold` / `Blocked`).
  - `src/services/claude_tui/hook_output_guard.rs` — bounded Claude
    Stop/SubagentStop transcript-tail reader with canonical-path containment.
  - `src/services/discord/response_sanitizer.rs::sanitize_provider_response` —
    terminal Discord fail-closed boundary.
  - `src/services/discord/turn_bridge/stream_tick.rs::guarded_bridge_rollover_edit`
    — raw streaming-rollover boundaries.
- legacy_modules: none. Do not add substring replacement or partial redaction
  for provider harness control data; classify and hold/block the whole response.
- invariants: inspect prose outside fenced and inline Markdown code; scope
  Claude fingerprints to Claude; require compound high-confidence markers for
  terminal blocking; hold partial/standalone control markers while streaming;
  never advance a rollover offset after a held or blocked frame; never log or
  echo matched raw text, transcript paths, or provider-supplied block reasons.
- hook_boundary: transcript path/read/parse failures fail open so the provider
  is not trapped in a Stop-hook retry loop; a classified Claude completion
  returns only the static block decision/reason and enters neither prompt-ready,
  broadcast, nor hook-registry delivery. `stop_hook_active=true` bypasses the
  second inspection to bound the retry.
- tests: `cargo test invariant_4371 --lib`; raw JSONL fixture coverage crosses
  the real watcher parser and Discord formatter, while gateway seams pin both
  streaming rollover paths to safe bodies/no offset progression.
- related_issues: #4371.

### `discord_outbound`

- canonical_modules: `src/services/discord/outbound/{message,policy,result,decision,delivery,transport,send_to_agent,send_target,send_gate,send_api,manual_delivery}.rs`; `src/services/message_outbox/source_registry.rs`; `src/services/discord/outbound/turn_output_controller/transport.rs`
  (#1006 v3 domain types, pure planner, delivery implementation, shared
  transport/dedup primitives, and the #3038 send-to-agent/manual outbound
  dispatch surface).
- legacy_modules: none; `src/services/discord/outbound/legacy.rs` (removed) was removed
  in #2535.
- do_not_edit_without_migration_plan:
  - `src/services/discord/formatting/delivery.rs::send_long_message_raw`
    (ordered-chunk continuation contract not yet modelled in v3).
  - `src/services/message_outbox.rs` is the PG-backed message outbox
    enqueue/claim/accounting surface. #4465 adds a deduplicated `held` staging
    state that workers cannot claim; callers activate it to `pending` only
    after their external authority check, or delete it when that check is stale;
    expired held rows are bounded by the shared outbox GC so a crash before the
    sidecar records the staged id cannot create permanent housekeeping residue.
    `src/services/message_outbox_recovery.rs`
    plus `message_outbox_recovery_support.rs` own exact-ID inspection and
    idempotent failed-row redrive (all below the giant-file threshold once
    `#[cfg(test)] mod` blocks are excluded; bugfix only until split).
- active_callsite_coverage: see
  [`discord-outbound-migration.md`](discord-outbound-migration.md) (table is
  the authoritative coverage record).
- invariants: every new `send` or `edit` from production code goes through
  `outbound::delivery::deliver_outbound` — never `channel_id.say`,
  `channel_id.send_message`, or raw `http.send_message` from a route or
  worker. Interaction-token responses (`ctx.say`, `ComponentInteraction`) are
  the only allowed exception per #1175.
- allowed_changes: `new_feature` only on the v3 `outbound/` submodules;
  `extraction` from `formatting.rs` requires a contract update for ordered
  chunk metadata.
- tests: per-module unit tests in
  `outbound/{message,policy,decision,result}.rs`.
- related_issues: #1006, #1175, #1280.

### `task_notification_card_authority`

- canonical_modules:
  - `src/services/discord/task_notification_delivery/{mod,store,gateway}.rs`
    owns semantic identity, PG lease/CAS state, stable Discord nonce, bot
    pinning, and classified create/edit/replacement delivery.
  - `src/services/discord/tui_prompt_relay/task_notification_prompt.rs` owns
    prompt observation/footer deferral; `session_relay_sink/task_notification_context.rs`
    owns card-before-answer promotion and exact reference selection.
  - `src/services/discord/gateway/outbound_messages.rs` adapts task-card
    create/edit operations to outbound v3. `src/services/discord/gateway.rs`
    (giant review surface; TurnGateway orchestration seam) maps structured
    Discord errors while `outbound/transport.rs` owns the nonce-aware Serenity
    create boundary and enforces the create nonce.
- durable_state: PostgreSQL `task_notification_card_state` is cluster-shared
  authority. The process-local store is a test/non-PG fallback only.
- invariants: one logical event row and stable nonce; ambiguous creates retry
  that nonce within Discord's bounded replay window (the PG row/message id is
  the durable authority, not an indefinite Discord nonce guarantee); transient
  edits never repost; replacement requires structured Discord `404/10008`; a
  non-empty task response is sent only after card confirmation and references
  that card; watcher direct fallback consults the exact PG event/turn fence and
  stays blocked until the referenced response is confirmed and its commit-fence
  decision has run; footer eviction requires the exact terminal `tool_use_id`.
- tests: `task_notification_delivery/tests.rs`,
  `session_relay_sink/task_notification_context.rs`, and
  `placeholder_live_events/tests.rs`, plus
  [pre-T3 terminal direct fallback](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher/terminal_direct_fallback.rs) for the fail-closed retry gate.
  `just test-non-pg` runs the non-PG task/card cases; `just test-postgres` runs every
  lib test, the unique-winner and crash-window replay cases included.
- related_issues: #4055, #3654, #4097.

### `policy_engine`

Removed in #9278 along with the policy pipeline and phase gates.

### `dispatch`

Removed in #9278 along with the legacy dispatch delivery, auto-queue and kanban modules.

### Managed Herdr session relay

Managed tmux session creation, watcher restore and kill routes retired in T3.
The live execution, durable row, source identity, and output delivery receipt
are separate authorities. The Herdr reader can reattach only the same recorded
execution. Successful output delivery must precede offset advancement; cancellation
or a replacement's stale nonce cannot acknowledge another execution's output.

- Session restart and reattachment: src/services/discord/recovery_engine/herdr_reader.rs.
- Exact stop and retirement: src/services/discord/herdr_terminate.rs.
- Output and turn completion: src/services/discord/turn_bridge/mod.rs.
- In-process replacement custody: src/services/discord/relay_coord.rs.
- Compare [historical watcher review surface](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/docs/agent-maintenance/change-surfaces.md#tmux_watcher) for pre-T3 audits only.

### `execution_identity_fence`

- canonical_modules: `src/services/discord/execution_identity.rs` (the
  `.spawn_nonce` read model, mounted at
  `services::discord::execution_identity` by a unix-gated `#[path]` declaration
  in the `services::discord` module) and the
  `WatcherIdentityFence` / `IdentityFencedRegistry` pair — since #5457 the fence
  itself lives in the [pre-T3 fences](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher_registry/fences.rs) child module and the
  fenced view stays in the registry root. Neither is unix-gated, and [pre-T3 fences](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher_registry/fences.rs)
  carries the `#[cfg(not(unix))]` shim pair. Switch: `config::ExecutionIdentityMode` +
  `RuntimeSettingsConfig.execution_identity_mode`, read live per decision by
  `tmux_watcher_registry::execution_identity_mode`.
- The dead-frontier cancellation site was removed with relay recovery. The remaining
  converted site is [pre-T3 foreign recovery](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tui_direct_pending_start/foreign_recovery.rs) (`STALE_FOREIGN_CANCEL_IDENTITY_SITE`).
- second conjunct (#5071 relay-tail S4, I-1): `TerminalDeliveryFence`, beside
  `WatcherIdentityFence` in [pre-T3 fences](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher_registry/fences.rs), chained onto the view by
  `IdentityFencePendingDelivery::with_terminal_delivery_fence` at that site
  and consumed by `commit_under_delivery_fence` inside the same
  registry lock (the r2 repair below replaced the original bool probe). It answers a DIFFERENT question from the identity conjuncts: not "is this
  the same watcher incarnation?" but "is a terminal delivery for the very turn
  being destroyed still in flight?". It refuses only while
  `LeaseSnapshot::identity_matched` finds the channel's `DeliveryLeaseCell`
  `Leased` under the probe's own `DeliveryLeaseKey`
  (`DestructiveCancelProbeSnapshot::delivery_lease_key`) with an unelapsed
  deadline on the `lease_now_ms` clock. Two deliberate differences from the #5067
  emission fence T3-A1 deleted: it is key-matched (a later turn's lease is not
  this destruction's business) and it expires (a dead holder cannot latch it). It
  is NOT gated by `ExecutionIdentityMode` — a bounded, identity-matched refusal
  has no Observe-only stage to roll out through.
- S4 r2 repairs to that conjunct. They landed in two files at the time; since
  #5457 split the fence layer out they span three — the fence implementation in
  [pre-T3 fences](https://github.com/itismyfield/AgentDesk/blob/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/discord/tmux_watcher_registry/fences.rs), the fenced view in the registry root, and
  `scripts/check_destructive_call_site_ratchet.py`:
  - **judge/commit atomicity.** The r1 shape read the lease through
    `DeliveryLeaseCell::read`, which drops the cell's payload mutex on return,
    and answered `bool`; the registry lock the CAS core holds is a different
    lock, so a `Sink`/`Bridge` `try_acquire` under the very key just judged
    absent could win before the removal ran. `TerminalDeliveryFence::
    commit_if_permitted` now judges AND performs the removal (and, on the
    canceling helper, the `cancel` store) inside one
    `DeliveryLeaseCell::with_state_locked` hold. The lock order that introduces
    — registry lock → lease payload mutex → registry DashMap shards — and the
    enumeration showing neither reverse edge exists are on the
    `TerminalDeliveryFence` doc comment, which is the source of truth for it.
    Mutation row `S4-m7` reopens the window; the atomicity target is
    `tmux_watcher_registry_restore_tests::delivery_fence_judgment_and_destruction_are_atomic_against_a_racing_acquire`.
  - **the conjunct is no longer optional.** `under_identity_fence` returns
    `IdentityFencePendingDelivery`, which has NO destructive method;
    `with_terminal_delivery_fence` consumes it and is the only way to reach
    `IdentityFencedRegistry`. Deleting the chained call at a site used to
    compile and still remove — silently unfenced — and now does not typecheck.
  - **`delivery_fence_bind` pairing.** The destructive ratchet counts
    `with_terminal_delivery_fence(` as its own category and requires the
    per-file count to EQUAL `identity_fence_bind`. The growth ratchet could not
    catch that omission on its own: dropping a binder is a decrease, which it
    allows by design.
- what the delivery conjunct still fails OPEN on, beyond the declared id-0
  collapse: a turn whose relay owner leased under the fallback-offset key from
  `tmux_watcher::turn_identity::pinned_delivery_lease_key`. That key is
  `(user_msg_id 0, started_at None, turn_start_offset Some(relay_range_start))`
  and the probe's key comes from `InflightTurnState::delivery_lease_key`,
  which passes no fallback offset and so never produces that shape — the two can
  never compare equal, so the conjunct permits however live the delivery is. The
  `TerminalDeliveryFence` doc comment carries the full residual enumeration.
- S4 covers only the stale foreign cancellation site. The `identity_fence_bind` and
  `delivery_fence_bind` entries in `scripts/destructive_call_site_baseline.json`
  identify the fenced call site.
- invariants, non_guarantees, rollout procedure and tests: NOT restated here.
  The runbooks are the source of truth and are anchored to the same symbols —
  [promotion criteria](../runbooks/execution-identity-promotion-criteria.md)
  (Legacy → Observe → Enforce formula, what Observe records),
  [Enforce rollout](../runbooks/execution-identity-enforce-rollout.md)
  (fail-closed contract, marker-absent pre-flight, revert, coverage limits),
  and the counter-exposure decision proposal
  [5399-observe-exposure-options](../design/5399-observe-exposure-options.md).
- related_issues: #5071 (T3-A0 #5394, T3-A1 #5398, relay-tail S4), #5396, #5399,
  #5411.

### `relay_reachability`

- canonical_modules: `src/services/discord/health/reachability.rs` (module root)
  and everything under `src/services/discord/health/reachability/**`. The
  receipt-index read path `src/services/discord/outbound/receipt_index.rs`
  (landed by #5071 T4-B3; read by `health/reachability/composite.rs`
  `observe_relay_verdict`) belongs to this surface too.
  The tree is unix-gated: its transcript coordinate is the `(dev, ino)` file
  identity of 4987 §-1.3, and `std::fs::Metadata` exposes no stable Windows
  equivalent.
- status: active in-band observation and health composition. The external
  input is retired; composition retains the absent-input `Unknown` behavior.
- invariants: obligation production is independent of the inflight row
  (4987 §-1.5 I14), and no verdict authorizes a destructive action or a
  redelivery (4987 §7.1 I15, S7 stays NO-GO). `TransportUnknown` is neither
  health nor a redelivery warrant: it contributes to degraded and its alarm text
  must carry the explicit "do not redeliver by hand" notice, because the
  success→commit crash window looks like a loss and is not one (4987 §-1.3b).
  `ReachabilityVerdict != Reachable` denies GREEN whatever the structural
  signals say (4987 §4.1); the converse does not hold.
- companion edits: changing the obligation rule requires reviewing the golden
  fixture corpus in `tests/fixtures/relay_obligation/` and running
  `just reachability-mutation-runner`. Rust framing and cursor rules remain
  pinned by `services::discord::health::reachability::obligation::tests`.
- non_guarantees: `scripts/check_reachability_row_independence.py` (run by
  `scripts/ci-script-checks.sh`) enforces I14 as a source **lint, not a type
  proof** — `InflightTurnState` is `pub(in crate::services::discord)`, so the
  compiler accepts an import this gate rejects. The scan is lexical over
  neutralized Rust, and it closes two routes around that text: it follows
  `include!("...")` into the included file, transitively, and refuses an
  argument it cannot resolve to a file on disk; and it forbids every name a
  `pub use` anywhere under `src/**` launders out of the inflight module —
  expanded leaf by leaf, closed transitively across further `pub use` hops,
  with a `*` re-export forbidding the laundering module's own name because its
  exports cannot be enumerated, and with a `self::<name>` head first rewritten
  through that same file's own `use` bindings (`use path as alias;` and the
  bare `use path::Name;` alike, chained), so a re-export laid over a private
  file-local alias is not a way out. That rewrite is file-local and stops
  there — the gate is a bounded lexical closure, not a resolver. What it still
  does not see: `#[path = "..."]` module
  redirections (resolving one depends on inline-module nesting, and this tree's
  own uses point inside its own directory, which the file scan already owns),
  glob imports (`use x::*;` binds a set this scan cannot enumerate, so a name
  arriving through one is not resolved), any other macro, a launderer outside
  `src/**`, and an inflight path a macro
  assembles from string fragments. The name closure is by spelling, so a tree
  item that merely shares a laundered name is a false positive it accepts
  rather than a hole it leaves.
  Its ghost-path check is lexical too: `not yet on disk` exempts only the
  concrete source path immediately before the marker in the same bullet,
  before another concrete path appears.
  Real enforcement needs a crate boundary and is out of this series' scope.
  I15 is likewise a convention plus a lint: 4987 §-1.5 records the decision not
  to move the destructive `RelayRecoveryActionKind` variants behind a private
  constructor.
- do_not_edit_without_migration_plan: n/a (new surface, no giant file; the tick
  must not be added to `health/recovery.rs`, which is registry-tracked — 4987
  §9.4 puts the future reachability tick in `runtime_bootstrap/spawns.rs` as an
  independent task).
- active_callsite_coverage: n/a (no consumer exists yet, by design). Since
  #5071 T4-B2a that "by design" is machine-checked: exactly one file outside the
  tree may name the module — `src/services/discord/health.rs`, and only in the
  `mod` declaration. Naming it anywhere else there would re-export it under an
  alias the consumer scan cannot recognise, which is also why the scan reads the
  bare module name inside `use` items rather than only qualified
  `reachability::` paths: `use super::reachability as rx;` is a consumer.
  `scripts/check_reachability_canonical_equivalence.py` also rejects a
  `warn_bound`/`fail_bound` appearing inside the tree, because 4987 §10 makes a
  hardcoded threshold at S1 a NO-GO: the bounds are the OUTPUT of the 30-day
  observation. Both are source lints, not type proofs — the alias shapes they
  catch are the lexically visible ones, and a path a macro assembles from string
  fragments or a `#[path]` redirection still passes. The destructive half is not
  duplicated there: a destructive call site added to this tree moves
  `scripts/check_destructive_call_site_ratchet.py`, whose four categories are
  exactly 4987's destructive surfaces. The observation task's spawn joins the
  allowlist in T4-B2c, and widening it means widening the declaration-only rule
  in the same change.
- tests: `services::discord::health::reachability::{verdict,discovery,tail,obligation}::tests`
  in the nextest lib run; `tests/test_reachability_row_independence.py` and
  `tests/test_reachability_canonical_equivalence.py` for the gates themselves;
  `just reachability-mutation-runner` for the Rust half of the mutation runner,
  which needs a compiler and is therefore out of the fast lane.
- related_issues: #5071, #4987, #4986, #4974.

### `dashboard_routes`

- canonical_modules: `src/server/routes/*.rs` (per-domain route module), including
  the protected exact-ID `src/server/routes/message_outbox.rs` operator surface.
  The auto-queue, kanban, escalation and review decision routes were removed.
- legacy_modules: none; retired route fallback history is documented in
  `known-legacy.md`.
- do_not_edit_without_migration_plan (giant-file routes):
  - `src/server/routes/docs.rs` was decomposed by #3836 into a thin route
    facade plus `src/server/routes/docs/{guides,inventory,taxonomy}.rs`. The
    ordered endpoint inventory is in `docs/data/api-endpoints.json`. Keep
    new endpoint data there and preserve `scripts/check_api_docs_coverage.py`.
  - `src/server/routes/{agents,agents_crud,agents_setup}.rs`.
- active_callsite_coverage: retired DB compatibility history is tracked in
  `known-legacy.md`.
- invariants:
  - `/api/inflight/rebind` is the only synthetic inflight writer: in
    `src/server/routes/health_api.rs` (a production giant, so keep it named
    here — the `giant_files` warning check resolves giants by the explicit path
    written on this page), `health_api::rebind_inflight_handler` delegates to
    `health::handle_rebind_inflight` for the write.
  - Dashboard routes never write to canonical config files; they read DB
    state and emit events.
- allowed_changes: existing route responsibilities may grow for fixes and
  clarification. Register new routes in the route inventory generator.
- tests: per-route module tests.
- related_issues: split issues TBD (file under follow-up).

### `cli_runtime`

- canonical_modules: `src/cli/*.rs`.
- legacy_modules: none.
- do_not_edit_without_migration_plan (giant-file):
  - `src/cli/doctor/orchestrator.rs` (giant review surface).
  - `src/cli/{init.rs (1448), client.rs (2955), direct.rs (1781),
    dcserver.rs (1560)}`.
- active_callsite_coverage: n/a.
- invariants: LaunchAgent plist and runtime layout are generated only — see
  the matrix in `docs/source-of-truth.md`.
- allowed_changes: `bugfix` only, except per #5071 T2-W B3a-1,
  `src/cli/intake_outbox.rs` may host the DB-row-read-only `dispatched-audit`
  feature and `src/cli/args.rs`, `src/cli/run.rs`, and `src/cli/mod.rs` may
  contain its purely mechanical clap registration, dispatch arm, and module
  registration. `config::load` may harden secret-bearing config-file permissions
  via `utils::secret_file::audit_or_harden_secret_file` and create
  `config.data.dir`.
  That exception does not permit feature growth in any giant on this surface;
  the PG-cutover retention plan remains owned by #1239.

### `runtime_core`

- canonical_modules: `src/config.rs`, `src/runtime_layout/mod.rs`,
  `src/server/mod.rs`, `src/receipt.rs`, `src/github/sync.rs`,
  `src/services/cluster/task_claims/claim.rs` (cluster-aware
  task-dispatch claim coordination), `src/services/cluster/node_registry.rs`
  (cluster role/leader-failover coordination), `src/server/worker_registry.rs`
  (supervised-worker registry / leader-only lifecycle), and
  `src/server/worker_recovery.rs` (worker-local restart budget/backoff execution).
- legacy_modules: none — these are shared runtime coordination surfaces.
- do_not_edit_without_migration_plan (giant-file):
  - `src/receipt.rs` (giant review surface).
  - `src/server/maintenance.rs` (removed) decomposed in #4710 into
    `src/server/maintenance/mod.rs` (registry + scheduler loop, now below the
    1000-line giant threshold) and `src/server/maintenance/storage_jobs.rs`
    (the storage/voice `MaintenanceJob` impl cluster). No longer a giant.
- active_callsite_coverage: n/a.
- invariants: config precedence, runtime path generation, receipt
  persistence, and GitHub sync must keep their existing owner-specific
  contracts; split work needs a dedicated extraction issue before new feature
  logic lands here.
- allowed_changes: `bugfix` only; new feature logic must land in smaller
  owner-specific modules or a scoped extraction branch.
- tests: owner-specific tests.
- related_issues: #1786, #1787.

### `db_layer`

- canonical_modules: `src/db/{mod,postgres,schema}.rs` and per-domain modules.
- legacy_modules: retired SQLite migration history only (see
  `known-legacy.md`).
- do_not_edit_without_migration_plan (giant-file):
  - `src/db/postgres.rs` (giant review surface; #4800 raises the runtime pool acquire timeout from 3s to 10s as burst-absorption margin after moving long-lived singleton advisory locks onto dedicated connections; #4249 adds typed connect-failure classification plus an eager 10s startup/migration pool followed by eager activation of the separate runtime pool inside one retry/alert envelope; #3651: the `FOREGROUND_RESERVE` process-global, the `background_should_yield` backpressure predicate + pure `should_yield_for_counters` helper, the `clamp_foreground_reserve` helper that keeps the background budget >= 1 for small `pool_max` configs, reserve install+clamp in `connect`, and the predicate + clamp unit tests; #3690: preferred_intake_node_labels upsert/sync + COALESCE preserve; #3692: `agent_roster_sync_enabled` leader-ownership gate on the roster sync; #3722 adds the bounded startup advisory lock wrapper plus concurrency coverage for migration/config-audit/reseed startup sections).
  - `src/db/session_transcripts.rs` is a retained PG-cleanup surface (now below
    the giant-file threshold; bugfix only).
  - `src/db/prompt_manifests/` (directory, refactored).
  - `src/db/intake_outbox.rs` is the intake-node-routing claim/transition/sweep
    surface, with operator force-fail isolated in
    `src/db/intake_outbox_force_fail.rs`; both production surfaces are below the
    giant-file threshold once `#[cfg(test)] mod` PG coverage is excluded
    (bugfix only; +4 from #5071 T2-W B3a-1 mechanically extracting the provider
    guard for audit reuse, non-behavioral).
  - #5071 T2-W S-W2 is a same-shaped B3a-1 exception: the new receipt-backed
    `done` authority lives only in `src/db/intake_outbox_delivery_proof.rs`.
    `src/db/intake_outbox.rs` remains bugfix-only and is deliberately untouched;
    adding this authority there would widen the claim/transition surface.
  - #5071 T2-W S-W3 extends that sibling authority with bounded stale `spawned`/`dispatched` settlement and NULL-clock operator repair. Frozen `src/db/intake_outbox.rs` stays untouched; scheduling lives in capped `runtime_bootstrap/intake_delivery_sweep.rs`.
- active_callsite_coverage: PG-only cleanup tracked per #1237/#1238/#1239 —
  see `known-legacy.md`.
- invariants: production reads/writes go through `AppState::pg_pool_ref()`,
  except per #5071 T2-W B3a-1: the one-shot, migration/reseed-free
  `cmd_dispatched_audit` path uses `db::postgres::connect` directly before
  `list_dispatched_audit`, because `build_app_state` would run migration and
  reseed. Retired DB compatibility handles must not be reintroduced as live
  route fallbacks.
- allowed_changes: `bugfix` on existing path; `new_feature` MUST use PG.
- tests: PG-backed module tests (the former `src/integration_tests/postgres_only/` (removed) suite is gone).
- related_issues: #843 epic, #1237, #1238, #1239.

### `services_misc_giants`

The remaining giant-file modules under `src/services/` not covered above.
Line counts are *production* LoC snapshots (the `Prod` column in
`module-inventory.md`, which excludes `#[cfg(test)] mod` blocks). Documentation
integrity checks warn about retired or missing giant paths; contextual numbers
need not match ordinary LoC churn.

- `src/services/onboarding/mod.rs` (giant review surface) — service-layer route support surface
  split out of the large dashboard route modules. (`src/services/onboarding.rs` (removed)
  and `src/services/api_friction.rs` (removed) have been removed/decomposed.)
- `src/services/claude.rs` (giant review surface; +9 net from #4553 replacing dead native cache-TTL launch wiring with guarded gateway-proxy launch decisions and covering the simple-command spawn; -21 from #4113 backend_routing/availability extraction),
  `src/services/codex.rs` (giant review surface) —
  provider adapters. (#3034 removed dead non-cancel `execute_command_simple*`
  twins from the claude/codex/gemini adapters and a superseded
  `select_counterpart_from` from provider. #3263 added the Codex max-of-cache
  context-window fallback (now cache-first for both `Some(model)` and the
  provider-default `None` path — constant only on absent/unusable cache),
  documented per-provider context-window intent, and a
  `codex_context_window_from_cache` unit-test module. #3281 truthified the
  Claude TUI producer-exit `lines=` count via `ReadHarvestStats` and added
  `claude_tui_zero_harvest_*` observability events for delivered turns that
  forwarded nothing. #3038 S1: +101 from extracting the warm-followup stranded
  prompt-draft recovery block into `recover_claude_tui_stranded_prompt_draft`
  with the `#[must_use] ClaudeTuiDraftRecoveryOutcome` carrier — behaviour-
  preserving, the +101 is the new outcome enum, the two verbatim-extraction doc
  contracts, and the call-site `match` dispatch (the recovery body itself is a
  move). #3038 S3 relocates the TUI warm/follow-up hosting cluster into
  [pre-T3 Claude TUI hosting](https://github.com/itismyfield/AgentDesk/tree/8fe53725d68c7b6ddbdf4d24ea7e305b89f958df/src/services/claude_tui/hosting) child modules, ratchets claude.rs at 2950
  production LoC, and leaves the #3262 turn-lock machinery in the claude.rs
  root. #3711 adds +12 in codex.rs to persist Codex TUI rollout markers when
  idle relay bindings are registered, so dcserver restart rehydrate has a
  stable rollout identity. #3744 retired the unwired generalized envelope and
  fresh-fork dev-role dedup stubs from provider.rs, leaving only the live Codex
  resumed-session compaction path. #3823 adds Codex launch binary/version
  diagnostics so skills/list failures caused by CLI/app skew are traceable.
  #4047 adds typed fallback pane-readiness plumbing so structured JSONL sessions
  cannot obtain a pane-scrape readiness value. #4411 adds the kill-switched
  Codex TUI warm-followup gate and per-pane turn serialization; detailed reuse
  policy remains isolated in `codex_tui/warm_followup.rs`.)
- `src/services/codex_tui/input.rs` (giant review surface) — Codex TUI input readiness
  detector and prompt delivery surface (#2399 hardened the post-turn
  handoff deadline). Treat as giant-file territory; split before adding
  non-bugfix behavior beyond the readiness/cancel contract. #4411 promotes the
  existing action planner to production, consumes composer-ready signals once,
  and requires two live draft snapshots before a warm submit may be replayed.
- `src/services/tmux_common.rs` (giant review surface) — Claude/Codex TUI pane-capture
  heuristics: ready-for-input, prompt-draft vs idle-suggestion-ghost, active-work
  streaming, MCP-auth banner, and `/effort` selector detection, plus session
  temp-file paths. Treat as giant-file territory; split focused detector helpers
  before adding non-bugfix behavior. (+ #3924 recognizing a STRANDED Discord
  follow-up draft — `❯ [User: …] <text>` whose submit Enter was dropped, sitting
  below a finished-turn block under idle chrome — as a recoverable draft so the
  recovery net's JSONL transcript cross-check fires instead of a 120s TUI kill,
  while keeping submitted history and non-injected idle ghosts classified as
  not-a-draft. The capture-side stranded gate keys ONLY on shape — `[User:]`
  composer line under idle chrome with NO response glyph (`⏺`/`✻`) below it; it
  deliberately does NOT use the `Tools: 0 done` footer as a running signal,
  because a FINISHED 0-tool turn prints it too (#3924 codex re-review). Whether
  such a shape is genuinely stranded vs a live just-submitted turn is decided by
  the AUTHORITATIVE transcript turn-state in `claude_tui_followup_stranded_prompt_
  draft_state`, not by the pane.)
- `src/services/routines/{store.rs (1377),
  discord_log.rs (1344), agent_executor.rs (1044)}` — durable routine storage,
  Discord notification plumbing, and agent
  execution are the canonical scheduled JS routine surfaces. Split focused
  helper modules before growing these files again.
- `src/services/platform/binary_resolver.rs` (giant review surface) — provider CLI resolver
  surface. #3823 adds macOS Codex.app fallback discovery and all-candidate
  Codex semver probing so AgentDesk prefers the newest compatible Codex binary
  instead of silently launching a stale npm shim. #4619 threads the opaque
  `ClaudeBinary` capability newtype through the resolver so the resolved Claude
  path can only be consumed via `ClaudeCommandBuilder` (raw `Command::new`
  by-construction blocked). #4627 completes resolver-layer sealing: the public
  generic `resolve_provider_binary("claude")` scrubs `resolved_path` /
  `canonical_path` / `exec_path` to `None` and redacts raw-path components from
  the `attempts` diagnostics (structure preserved, so `attempts` cannot be parsed
  back into a raw path), and the sole sanctioned raw-path seam
  `resolve_claude_binary_sealed` takes a `ClaudeSeal` that only
  `claude_command.rs` can build, so `ClaudeBinary::resolve` is its only caller.
- `src/services/discord_config_audit.rs` (below the giant threshold after its
  responsibility-based decomposition; config-audit agent sync retains leader ownership).
- `src/services/discord/inflight/save_store.rs` (below the giant threshold; crossed the 1000
  threshold in #4185 — added the restart-only locked `full_response` patch
  helper `patch_restart_full_response_if_identity_unchanged` (identity +
  restart_mode/generation equality + rebind/output_path invariance + id-0
  offsetless refusal + response_sent_offset boundary check; +14 from the r2
  already-relayed raw/cleaned prefix-equality guard before replacing durable
  text) plus its regression tests, so the API_FRICTION-cleaned response reaches
  restart-preserved rows that the broad guarded save intentionally refuses) —
  guarded inflight save/patch authority. Preserve identity guards when
  extending its existing responsibility; size alone does not require decomposition.
- `src/services/turn_orchestrator.rs` (giant review surface; +3 from #3293 declaring the
  `registry_purge` child module — the non-creating `peek` lookup and the
  operator-gated `remove_idle_entry` purge live in
  `turn_orchestrator/registry_purge.rs`, outside the frozen module root; +95
  from #3864 moving SIGTERM queue-restore merge inside the mailbox actor; +10
  from #4018 round-2 adding the distinct `MonitorAutoTurn` active-turn marker
  while keeping monitor turns background for queue-yield/cancel semantics).
- `src/services/discord/standby_relay.rs` (removed) was the gateway-less worker
  standby relay and reached 1012 production LoC. #4765 crossed
  the threshold while fixing the mac-mini dash channel relay miss: durable
  `turn_start_offset` baseline shared by both spawn paths (initial +
  RuntimeReady re-spawn), a TUI fallback that relays the terminal assistant
  event when the JSONL has no `result` line, drain-grace waiting with a
  result-first expiry rescan, and the `resolve_expiry_delivery` orchestration.
  Completion draining, terminal-response selection, and identity-guarded
  delivery shared one durable cursor contract. The giant file registry entry
  was retired when the relay was removed.

Same rule: `bugfix` only without a split issue.

## Shared API Helpers

For new HTTP route logic that paginates over Postgres-backed lists, prefer the
shared helper `crate::utils::api::clamp_api_limit` (in `src/utils/api.rs`) over
inline `limit.clamp(1, 2000)` calls. The helper applies the standard API-limit
shape (default 50, clamped to 1..=2000) and is the single canonical site for
that bound — `scripts/audit_maintainability/checks/limit_clamp_duplication.py`
flags any new inline `clamp(1, 2000)` outside the helper definition (#1698).
For non-standard bounds, extend `clamp_limit(limit, default, max)` rather than
reintroducing bespoke clamp expressions.

## Updating This Page

- Do not refresh contextual LoC numbers for ordinary churn. Update this page
  only when ownership, canonical module mapping, giant-threshold membership, or
  operational guidance changes. Integrity checks use the `Prod` column in
  `module-inventory.md` and warn about missing, non-production, or retired paths.
- When a responsibility moves, update its canonical module and planning entry
  when useful. `python3 scripts/generate_inventory_docs.py --sync-giant-docs`
  refreshes the measured giant-path block below.
- Newly crossing `1000` production lines produces a warning with file and raw
  delta. Owner, keep reason, deadline and decomposition issue remain advisory;
  no registration or split is required to pass CI.
- For tracked Shell and Python files under `scripts/`, the giant-script guard
  enforces the raw line caps in `scripts/giant_file_registry.toml`. A script
  at 1,000 lines or more needs a cap, and growth past that cap fails CI.



## #5071 cancellation custody

Relay coordination retains process-local source/parser/render custody during
cooperative replacement. It is not a journal, receipt writer, or detached drain.
The shared custody boundary is src/services/discord/relay_coord.rs; the durable
identity and delivery acknowledgement remain separate.

<!-- BEGIN GENERATED: GIANT PATHS -->
Measured giant paths (planning metadata remains manual):

- `src/cli/client.rs`
- `src/cli/dcserver.rs`
- `src/cli/doctor/orchestrator.rs`
- `src/cli/init.rs`
- `src/config/test_instance/environment.rs`
- `src/db/campaigns.rs`
- `src/db/dispatched_sessions/hosted_execution.rs`
- `src/db/postgres.rs`
- `src/receipt.rs`
- `src/services/agy_acp/relay/recorded_turn.rs`
- `src/services/claude.rs`
- `src/services/claude/herdr_turn/handoff.rs`
- `src/services/claude_tui/hook_relay/ordered_queue.rs`
- `src/services/codex.rs`
- `src/services/codex/herdr_turn.rs`
- `src/services/codex_tui/input.rs`
- `src/services/discord/commands/control.rs`
- `src/services/discord/commands/restart/herdr.rs`
- `src/services/discord/herdr_terminate.rs`
- `src/services/discord/previous_provider_session.rs`
- `src/services/discord/router/message_handler/headless_turn.rs`
- `src/services/discord/router/message_handler/intake_turn.rs`
- `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs`
- `src/services/discord/runtime_bootstrap/gateway_lease.rs`
- `src/services/discord/task_notification_delivery/store/response_fence.rs`
- `src/services/discord/tui_prompt_relay/rehydration.rs`
- `src/services/discord/turn_bridge/terminal_outcome_delivery.rs`
- `src/services/discord/turn_finalizer/native_effects.rs`
- `src/services/discord/turn_presence/activity.rs`
- `src/services/discord/turn_stop/codex_stop_delivery.rs`
- `src/services/herdr_launch.rs`
- `src/services/onboarding/mod.rs`
- `src/services/platform/binary_resolver.rs`
- `src/services/session_host/herdr_gate.rs`
- `src/services/tmux_common.rs`
- `src/services/tui_o/writer/deliver.rs`
- `src/services/tui_o/writer/host.rs`
- `src/services/tui_o/writer/pieces.rs`
- `src/services/tui_o/writer/rotation/owe.rs`
- `src/services/tui_prompt_dedupe/binding_events.rs`
- `src/services/tui_prompt_dedupe/runtime_binding/codex_cursor.rs`
- `src/services/turn_orchestrator.rs`
- `src/services/turn_orchestrator/native_settlement/phase.rs`
- `src/services/turn_orchestrator/queued_head/v2/source_admission.rs`
<!-- END GENERATED: GIANT PATHS -->
