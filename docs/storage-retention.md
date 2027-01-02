# Storage Retention Policy

Vector-by-vector retention, deletion, and archive rules for the AgentDesk runtime,
plus the operator runbook for initial cleanup and the post-rollout observation
report. Scope covers disk-backed artifacts (`target/`, worktrees, log files, hang
dumps) and Postgres-backed event tables.

Tracking issue: [#1094](https://github.com/itismyfield-org/agentdesk/issues/1094)
("storage 보존 정책 문서 + 최초 회수 + 2주 관찰 리포트").

Prerequisite context:

- [#1091 / 909-2] Dynamic maintenance scheduler (`register_maintenance_job` /
  `spawn_maintenance_scheduler`) — **dead as of #5463**: it has zero registered
  jobs and zero callers. Every
  job below actually runs on the `src/server/maintenance` registry with its registered worker scope.
- [#1092 / 909-3] Storage maintenance jobs wired: `target_sweep`,
  `worktree_orphan_sweep`, `hang_dump_cleanup`.
- [#1093 / 909-4] DB retention job wired: `db_retention`.
- Cross-reference: [`docs/ci/sccache-setup.md`](ci/sccache-setup.md) — why
  `target/` bloats and how sccache dampens rebuild cost post-sweep.
- Cross-reference: `codex-campaign-prompt-2026-04-24-r4.md` (operator-local; the
  ops playbook directory is gitignored) — campaign runbook that called 909-5
  out as the closing deliverable.

---

## 1. Policy Overview

AgentDesk produces four durable storage vectors. Each has a distinct *producer*,
*growth pattern*, and *acceptable steady-state ceiling*. The retention policy for
each vector is owned by exactly one maintenance job; nothing else is permitted to
reach into these paths during normal operation.

Steady-state targets (post-cleanup):

| Vector              | Steady-state ceiling | Prior observed peak |
|---------------------|----------------------|---------------------|
| `target/`           | ~10–20 GB            | 178 GB              |
| Worktrees           | < 5 GB               | unbounded (orphans) |
| Log files + dumps   | < 2 GB               | grows weekly        |
| Postgres event data | < 1 GB               | grows per-dispatch  |

Total runtime disk budget after 909-3/909-4/909-5 land: **≤ 30 GB** on a healthy
host — small enough to live inside the SSD comfort zone of a Mac mini deployment.

---

## 2. Retention Matrix

Each row is a (vector × action × job) tuple. If a vector is not in this table,
**nothing** touches it automatically — add a row before writing a sweeper.

| Vector                                    | Retention                                   | Action                                                      | Maintenance Job                   | Cadence  |
|-------------------------------------------|---------------------------------------------|-------------------------------------------------------------|-----------------------------------|----------|
| `o_store/<channel>/agy-delivery/<provider>/done/` | 30 days from file modification | Delete finished replies and unused reply locks; open replies, unfinished clears, and replies whose relay log (`ar/<execution>`) or agy screen transcript still exists remain | `storage.tmp_pipeline_sweep` | Daily |
| `target/` (Cargo build outputs)           | 30 days since last access                   | `cargo sweep --time 30`                                      | `storage.target_sweep`            | Monthly  |
| `~/.adk/release/worktrees/<id>/`          | While a live host pane or the channel's latest resumable session (30 days) uses it | `git worktree remove --force` + `rm -rf` on orphans           | `storage.worktree_orphan_sweep`   | Hourly   |
| `<work folder>/<repo>/project-<item>…` (trees of project items, in `~/.adk/release/worktrees/` or the workspace's `worktree_dirs`) | Until the item is done or cancelled, its runs are settled and its sessions are closed; a tree with uncommitted changes or a commit on no remote ref stays and is told once in the owner channel | `git worktree remove` without force; the branch stays | `storage.worktree_orphan_sweep` | Hourly |
| `artifacts/` files and PG `artifacts` rows of project runs | 14 days after the last upload, and only while no run or item input of a project that is not archived names the hash | Delete the row, then files without a row | `storage.project_files` | Daily |
| `project-runs/*.log` (lock and stderr of a project tool call) | 14 days after the last call | Delete files older than the window | `storage.project_files` | Daily |
| `logs/adk-hang-*.txt` (hang diagnostics)  | 14 days                                     | Delete files older than the window                           | `storage.hang_dump_cleanup`       | Weekly   |
| `runtime/doctor/startup/<boot>.{json,lock}` | 7 days, and only once written before the body census window (`coverage_start` of the published journal header); an unreadable window keeps every record | Delete files other than the current boot's | `storage.tmp_pipeline_sweep` | Daily |
| `runtime/private_images/` | 7 days since modification | Remove expired regular files directly inside; do not follow links or visit subfolders | `storage.tmp_pipeline_sweep` | Daily |
| PG `message_outbox` (status='sent')       | 7 days                                      | `DELETE`                                                     | `storage.db_retention`            | Weekly   |
| PG `agent_quality_event`                  | 90 days                                     | `DELETE`, adding the deleted `turn_*` events to `turn_analytics_monthly_aggregate` in the same statement | observability retention sweep | Hourly   |
| PG `observability_events`                 | 30 days by default (`ADK_OBSERVABILITY_EVENT_RETENTION_DAYS`, 0 disables) | `DELETE` on `created_at` in batches of 5,000, skipping locked rows and pausing between batches on pool pressure or after 30 seconds | observability retention sweep | Hourly |
| PG `machine_resource_samples`             | 7 days by default (`ADK_MACHINE_RESOURCE_RETENTION_DAYS`, 1–3650 days) | `DELETE` on `observed_at_ms` in batches of 1,000 | Hub machine sample retention | On startup or promotion, then hourly |
| Voice SQLite `voice_log`, `voice_requests`, `voice_answers` and `voice_pauses` | 30 days from creation | Exclude expired conversation rows and delete local entries | [Voice process](../sidecars/voice/README.md) | On startup and hourly while running |
| Discord voice channel transcript | 30 days from each post's creation | Delete the bot's own messages. Keep channel, message ID and timestamp in `voice_posts` until deletion succeeds or Discord returns 404 | Voice process | On startup, hourly and on explicit prune |
| Voice SQLite `voice_usage` | Keep across calls, restarts and month boundaries | Retain billing figures without conversation text or audio | Voice process | Per request |
| Voice SQLite `identifies` | Rolling 24 hours | Ignore older reservations and delete them on cleanup | Voice process | On startup and hourly while running |
| PG `session_transcripts`                  | 90 days                                     | Copy to archive table, then `DELETE`                         | `storage.db_retention`            | Weekly   |
| PG `session_transcripts_archive`          | 180 days in total after the original `created_at`; time kept after archiving depends on when the weekly job runs | `DELETE` (on `created_at`) | `storage.db_retention` | Weekly   |
| PG `slo_aggregates`                       | 90 days                                     | `DELETE` (on `created_at`)                                   | `storage.db_retention`            | Weekly   |
| PG `turns_archive`                        | 365 days (on `finished_at`); the origin-receipt lookup (`GET /api/agents/{id}/input-result`) has no age bound, so older origins answer 404 | `DELETE` (on `finished_at`) | `storage.db_retention` | Weekly   |
| PG `audit_logs`                           | 180 days                                    | `DELETE` (on `timestamp`) | `storage.db_retention` | Weekly   |
| PG `recovery_audit_records`               | 180 days                                    | `DELETE` (on `created_at`) | `storage.db_retention` | Weekly   |
| PG `session_termination_events`           | 180 days                                    | `DELETE` (on `created_at`) | `storage.db_retention` | Weekly   |
| PG `api_friction_events`                  | 90 days; repeat-pattern detection now counts events in this 90-day window instead of all time | `DELETE` (on `created_at`) | `storage.db_retention` | Weekly   |
| PG `memento_feedback_turn_stats`          | 90 days (on `stat_date`, a `YYYY-MM-DD` string); the stats feedback totals now cover this 90-day window instead of all time | `DELETE` | `storage.db_retention` | Weekly   |
| PG `agent_recovery_checkpoint_events`     | 90 days (on `at`, index 0190); kept: each channel's newest 8 events by `seq`; the channel state row is never deleted. Nothing writes either table since #10202 | `DELETE` | `storage.db_retention` | Weekly   |
| PG `api_friction_issues`                  | 365 days on `COALESCE(last_event_at, updated_at, created_at)`, and only once no `api_friction_events` row of the fingerprint is left (the row is the GitHub-issue dedupe record and is not updated after the issue exists); a friction that returns after that files a new issue | `DELETE` | `storage.db_retention` | Weekly   |
| PG `turn_lifecycle_events`                | 30 days                                     | `DELETE` (on `created_at`)                                   | `storage.db_retention`            | Weekly   |
| PG `skill_usage`                          | 90 days                                     | `DELETE` (on `used_at`)                                      | `storage.db_retention`            | Weekly   |
| PG `turns`                                | 90 days                                     | Copy to `turns_archive` table, then `DELETE` (on `finished_at`) | `storage.db_retention`            | Weekly   |
| PG `prompt_manifest_layers`               | 30 days                                     | `UPDATE full_content = NULL, is_truncated = TRUE` (preserves hashes) | `storage.prompt_manifest_retention`| Daily    |
| PG `prompt_manifests` | Older than 90 days (on `created_at`) | Delete up to 1,000 oldest unlocked manifests per sweep only if every layer's `full_content` was already NULL. Layers are removed by cascade. Manifests first trimmed this sweep stay until a later sweep. | `storage.prompt_manifest_retention` | Daily |
| PG `kanban_cards`                         | **Forever**                                 | None — intentional permanent history                         | —                                 | —        |
| `dcserver.stdout.log`                         | 100 MB × 10 files by default            | Internal dcserver tracing writer rotates before append. Launchd stdout/stderr receive startup and error output only, with no periodic heartbeat. | Built into `logging.rs` startup    | Continuous |

The weekly DB retention job does not count or delete intake-outbox candidates.

Voice cleanup runs independently on the configured voice host. During downtime,
run `npm start -- prune` from `sidecars/voice` with the same OS account and bot
credentials. Deletion can be delayed until the next successful cleanup. The
sidecar retains only prepared synthetic clips and no source audio. Work requests
and quoted context follow the destination channel and session retention rules.

Server job implementations live under `src/services/maintenance/jobs/`; the production
wrappers are registered by `src/server/maintenance`. `storage.target_sweep`,
`storage.worktree_orphan_sweep`, `storage.tmp_pipeline_sweep`, `storage.hang_dump_cleanup` and `storage.project_files`
run on every node and keep one run record per host; `storage.db_retention` runs on the leader. Prompt-manifest
retention lives in `src/db/prompt_manifests/retention.rs` (status API in
`src/server/routes/prompt_manifest_retention.rs`).

The windows of the sweep jobs are constants in their job modules (`SWEEP_TIME_DAYS`,
`MAX_AGE`, `MIN_AGE`). One retention window is configurable:

- `prompt_manifest_retention.full_content_days` — default 30 days.

---

## 3. Initial Cleanup Procedure (One-Time, Manual Ops)

When 909-5 rolls out on a host that has been running without automated sweepers,
`target/` has historically grown to **178 GB**. The automated monthly
`storage.target_sweep` respects `--time 30`, which means it will only free
artifacts older than 30 days — so the first tick will under-recover on a fresh
install. Run the manual cleanup below **once** per host, then let the monthly job
take over.

### 3.1 Prerequisites

```bash
# Install cargo-sweep if not already present.
cargo install cargo-sweep

# Verify install.
cargo sweep --version
```

### 3.2 Dry-run inventory (recommended first)

```bash
# Measure current target/ size before touching anything.
du -sh ~/.adk/release/workspaces/agentdesk/target/

# Dry-run cargo sweep with an aggressive window; see what WOULD be removed.
cd ~/.adk/release/workspaces/agentdesk
cargo sweep --time 0 --dry-run
```

Record both numbers in the 2-week observation report (§5) under "baseline".

### 3.3 Execute cleanup

Choose one — `cargo sweep --time 0` is the lighter hammer, `cargo clean` is the
full reset.

**Option A — Full reset (`cargo clean`).** Fastest reclamation, but forces a
cold rebuild on the next `cargo build`. Use when the host has sccache wired
up correctly (see `docs/ci/sccache-setup.md`); cold rebuild will repopulate
from the sccache cache and complete in a fraction of the uncached cost.

```bash
cd ~/.adk/release/workspaces/agentdesk
cargo clean

# Confirm.
du -sh target/ 2>/dev/null || echo "target/ removed"
```

**Option B — Incremental sweep (`cargo sweep --time 0`).** Keeps recently-used
artifacts, removes everything else. Safer when sccache is not configured — the
next build only rebuilds the genuinely-evicted deps.

```bash
cd ~/.adk/release/workspaces/agentdesk
cargo sweep --time 0

du -sh target/
```

### 3.4 Verify steady state

After cleanup, one round-trip build + typical dev activity should stabilize
`target/` in the **~10–20 GB** band. Campaign worktrees inherit
`.cargo/config.toml`, which uses `sccache` and disables Cargo incremental
builds so one-off debug/test runs do not leave a separate
`target/debug/incremental/` cache in every worktree.

```bash
# Force a full rebuild to seed the new baseline.
cargo build --release

du -sh target/
# Expected: ~10 GB (release-only) to ~20 GB (release + debug + tests).
```

If post-rebuild size exceeds **30 GB**, something is wrong — see §6.

### 3.5 Enable automated maintenance

The leader scheduler and each node's local scheduler start the jobs registered in
`src/server/maintenance` on server boot. No operator action is required beyond
restarting `dcserver` after the deploy. Verify in the dcserver log that the
`storage.*` jobs ran.

Each of `storage.target_sweep`, `storage.worktree_orphan_sweep`,
`storage.hang_dump_cleanup`, `storage.db_retention` should be present with
`enabled: true` and a `schedule.every_ms` matching its cadence row above.

---

## 4. Parallel Vectors (Worktrees, Logs, PG)

The `target/` cleanup above is the only vector with a documented manual
intervention — the others either self-heal within an hour
(`worktree_orphan_sweep`) or accumulate slowly enough that waiting for the first
weekly tick is cheaper than a manual step. Still, on the very first deploy:

- **Worktrees**: list anything under `~/.adk/release/worktrees/` that isn't
  used by a live or resumable session and delete it. The hourly orphan sweep will
  catch residuals, but a one-shot manual clean accelerates recovery:

    ```bash
    ls -la ~/.adk/release/worktrees/
    # Cross-check against:
    psql -c "select session_key, status, cwd from sessions where cwd is not null"
    # Delete confirmed orphans with `git worktree remove --force` from the main repo.
    ```

- **Log files**: `adk-hang-*.txt` older than 14 days can be deleted immediately
  with a one-liner; the weekly job will keep it tidy afterwards.

    ```bash
    find ~/.adk/release/logs -name 'adk-hang-*.txt' -mtime +14 -delete
    ```

- **Postgres**: `storage.db_retention` runs weekly and is self-bootstrapping.
  No manual DELETEs recommended. There is no manual-trigger API; wait for the next scheduled run.

---

## 5. Two-Week Observation Report (Template)

Fill this in once at **T + 3 days**, **T + 7 days**, **T + 14 days** after
initial cleanup. Commit the filled copy to `docs/reports/storage-retention-<date>.md`
and link it from the tracking issue.

```
# Storage Retention Observation Report — <YYYY-MM-DD>

- Host: <node-a | node-b | ...>
- Deploy commit: <sha>
- Initial cleanup commit: <sha>
- Report window start: <YYYY-MM-DD HH:MM KST>
- Observer: <agent/person>

## Baseline (immediately before cleanup)

| Vector                  | Size       | Notes       |
|-------------------------|------------|-------------|
| target/                 | <GB>       | TBD         |
| worktrees/              | <GB>       | TBD         |
| logs/ adk-hang-*.txt    | <MB>       | TBD         |
| PG total (all tables)   | <GB>       | TBD         |

## T + 3 days

| Vector                  | Size       | Delta vs baseline |
|-------------------------|------------|-------------------|
| target/                 | <GB>       | TBD               |
| worktrees/              | <GB>       | TBD               |
| logs/                   | <MB>       | TBD               |
| PG total                | <GB>       | TBD               |

Job run counts (from the dcserver log):

- storage.target_sweep: <n> runs, <n> errors
- storage.worktree_orphan_sweep: <n> runs, <n> errors
- storage.hang_dump_cleanup: <n> runs, <n> errors
- storage.db_retention: <n> runs, <n> errors

## T + 7 days

(same shape as T + 3 days)

## T + 14 days

(same shape as T + 3 days)

## Findings

- TBD — did target/ stay under 30 GB?
- TBD — any orphan worktree accumulation?
- TBD — PG retention hit-rate vs expected.

## Action Items

- TBD
```

Put the filled reports in `docs/reports/` alongside
`cost-efficiency-908.md`; the file naming convention is
`storage-retention-<yyyy-mm-dd>.md`.

---

## 6. Troubleshooting

### 6.1 `target/` still grows past 30 GB after cleanup

Possible causes:

1. **sccache not hitting cache.** Check `sccache --show-stats`. If "Compile
   requests" is high but "Cache hits" is low, the cache isn't warmed. See
   `docs/ci/sccache-setup.md` §4.
2. **`storage.target_sweep` not running.** Look for "target_sweep completed" entries in the dcserver log within the last 30 days —
   the tracing line includes `cargo_sweep_available` and `invoked_sweep`, which
   localize the failure immediately.
3. **`cargo-sweep` binary missing on the host.** For an existing target directory, the job returns without sweeping when the binary is not on PATH; the completion report has `cargo_sweep_available=false`. Use `which cargo-sweep` to verify.

### 6.2 Worktrees pile up under `~/.adk/release/worktrees/`

- Check that the hourly job is running: look for `worktree_orphan_sweep` in the dcserver log.
- If the resumable-session keep-set query fails, the job logs `resumable-session keep-set query failed; cannot prove no live owner — skipping all deletions this run (fail-closed)`. Restore PG first. An unavailable host inventory also prevents deletion.
- The orphan detector compares directory paths against live host panes and the
  `sessions.cwd` of each channel's latest resumable session. Clear or end that
  session to unblock the sweep.

### 6.3 `storage.db_retention` reports zero rows affected

Expected on a fresh DB. If persisting beyond a week:

- Verify `migrations/postgres/0016_retention_tables.sql` ran (creates the
  archive/aggregate tables referenced by the job).
- Confirm the Postgres pool is available. Without it, the maintenance scheduler is skipped with the reason `postgres pool unavailable`; there is no separate DB-retention skip log.
- To inspect candidate rows, run the job's `WHERE` predicates as read-only
  `SELECT COUNT(*)` queries; the job has no dry-run mode.

### 6.4 Host disk keeps growing despite all jobs running green

Something is writing **outside** the four tracked vectors. Candidates:

- `dcserver.stdout.log` — dcserver rotates its internal tracing log at
  100 MB × 10 files by default. Override with
  `AGENTDESK_DCSERVER_LOG_MAX_BYTES` and `AGENTDESK_DCSERVER_LOG_MAX_FILES`.
- MCP server caches (memento, codex-helper) — check `~/.cache/` and
  `~/Library/Caches/`.
- Cargo registry under `~/.cargo/registry/` — bounded but can reach several GB;
  run `cargo cache --autoclean` quarterly.

Report novel vectors back to the tracking issue so the retention matrix above
gets a new row.

---

## 7. Related Documents

- [`docs/ci/sccache-setup.md`](ci/sccache-setup.md) — sccache config that keeps
  post-sweep rebuild cost predictable.
- `codex-campaign-prompt-2026-04-24-r4.md` (operator-local; the ops playbook
  directory is gitignored) — campaign 909 runbook (909-5 = this doc).
- [`docs/source-of-truth.md`](source-of-truth.md) — §retention for the
  long-form rationale behind the 7/30/90-day horizons.
- [`docs/reports/cost-efficiency-908.md`](reports/cost-efficiency-908.md) —
  parallel cost-observability report template that this one mirrors.


### Outbox image payloads

Outbox bytes are cleared by the existing lease-owned sent UPDATE immediately on
success, leaving the permanent dedupe sentinel intact. Failed outbox images retain
bytes for redrive until the existing seven-day whole-row GC. Do not null failed
attachment triplets: that would turn a later redrive into a text-only delivery.
