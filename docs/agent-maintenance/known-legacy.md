# Known Legacy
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

## Update Cadence

When an entry's cleanup-owner issue closes, remove the entry from this page
in the same PR that closes the issue. New legacy paths discovered by
inventory generators (`scripts/generate_inventory_docs.py`) or audits should
be added with the cleanup owner pre-filed; do not park unowned legacy here.
