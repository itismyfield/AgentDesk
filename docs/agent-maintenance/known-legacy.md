# Known Legacy
<!-- doc-path-refs: removed src/services/discord/health/rebind_request.rs src/services/discord/recovery_engine/manual_rebind/adoption.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/manual_rebind/live_bridge_guard.rs -->

> Code paths that are intentionally legacy on `main`. Each entry has a cleanup
> owner issue. Touch these paths only inside the scope of the listed issue or
> for a single narrow bugfix; do not extend them with new logic.
>
> Last refreshed: 2026-12-21 (against `main` @ `209cb443c3`).
> Baseline note: legacy SQLite adapter crates are absent from the default
> `cargo tree`.

## Schema Reminder

Every entry uses the common §8 schema: `feature`, `canonical_modules`,
`legacy_modules`, `do_not_edit_without_migration_plan`,
`active_callsite_coverage`, `invariants`, `allowed_changes`, `tests`,
`related_issues`.

## `/api/inflight/rebind`

- feature: `tmux_watcher / orphan_recovery`
- canonical_modules:
  - Route: `src/server/routes/health_api.rs` (`rebind_inflight_handler`),
    registered in `src/server/routes/domains/runtime.rs`.
  - Body parsing and handler: `src/services/discord/health/rebind_request.rs`
    (`parse_rebind_body`) and `src/services/discord/health.rs`
    (`rebind_inflight`).
  - Inflight state writer and adoption gates:
    `src/services/discord/recovery_engine/manual_rebind/live_bridge_guard.rs`
    (`rebind_inflight_for_channel`) and
    `src/services/discord/recovery_engine/manual_rebind/adoption.rs`
    (`ensure_synthetic_rebind_allowed`, `rebind_initial_offset_with_floor`).
  - Synthetic-row reaping: `src/services/discord/inflight/rebind_reap.rs`
    (`reap_abandoned_rebind_origin_locked`).
- legacy_modules: none — this route is the canonical orphan-recovery entry
  point per #896.
- do_not_edit_without_migration_plan: it is NOT legacy. It is listed here
  because agents have repeatedly tried to add other inflight writers; this
  page makes the contract explicit.
- active_callsite_coverage: n/a.
- invariants: `/api/inflight/rebind` is the ONLY synthetic writer of an
  inflight state file. Other producers must run through the regular tmux
  watcher lifecycle.
- allowed_changes: `bugfix`, `extraction` (provided the single-writer
  invariant is preserved); no `new_feature` that introduces a parallel
  synthetic writer.
- tests: PG-only high-risk recovery suite under
  [T3 이전 high risk recovery](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/high_risk_recovery.rs) and the inflight
  cancel/recovery suites.
- related_issues: #896 (origin), #1283 (cancel-induced death immediate
  re-attach), #1138 (lifecycle restructure).

## Update Cadence

When an entry's cleanup-owner issue closes, remove the entry from this page
in the same PR that closes the issue. New legacy paths discovered by
inventory generators (`scripts/generate_inventory_docs.py`) or audits should
be added with the cleanup owner pre-filed; do not park unowned legacy here.
