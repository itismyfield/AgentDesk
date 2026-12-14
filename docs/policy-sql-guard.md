<!-- doc-path-refs: removed policies/lib policies/review-automation.cap.yaml policies/timeouts/active-monitor.cap.yaml scripts/check_policy_db_capabilities.py src/engine/sql_guard.rs -->
# Policy SQL Guard And Capability Manifest

This document is the source of truth for the policy SQL guard boundary and the
MVP shape of future policy capability manifests.

## Trust Boundary

Policy files under `policies/` are trusted automation, not untrusted plugins.
They are repo-reviewed JavaScript hooks that can call AgentDesk bridge APIs to
coordinate cards, dispatches, queue entries, GitHub automation, tmux sessions,
loopback HTTP, and database state.

The raw DB bridge remains available for transitional and operator-owned policy
code. The SQL guard is therefore not a full SQL sandbox. It blocks specific
state-transition writes that already have typed bridge APIs, while other raw
reads and writes remain allowed until a policy slice is migrated behind a typed
facade or a per-policy capability manifest.

## Current Runtime Guard

`src/engine/sql_guard.rs` blocks the following direct raw SQL writes through
`agentdesk.db.execute` and `ExecuteSQL` intents:

| Target | Blocked write | Required facade |
| --- | --- | --- |
| `kanban_cards.status` | `UPDATE` assigning `status` | `agentdesk.kanban.setStatus(cardId, newStatus)` |
| `kanban_cards.review_status` | `UPDATE` assigning `review_status` | `agentdesk.kanban.setReviewStatus(cardId, status, opts)` |
| `kanban_cards.latest_dispatch_id` | `UPDATE` assigning `latest_dispatch_id` | `agentdesk.dispatch.create()` or related dispatch helpers |
| `task_dispatches` | `INSERT`, `REPLACE`, `UPDATE`, `DELETE` | `agentdesk.dispatch.create()/markFailed()/markCompleted()/setRetryCount()` |
| `card_review_state` | `INSERT`, `REPLACE`, `UPDATE`, `DELETE` | `agentdesk.reviewState.sync(cardId, state, opts)` |
| `auto_queue_entries` | `INSERT`, `REPLACE`, `UPDATE`, `DELETE` | `agentdesk.autoQueue.updateEntryStatus(entryId, status, source, opts)` |

Raw DB usage can be audited with: `grep -rn "agentdesk.db." policies/`. New raw
DB callsites must migrate to a typed facade or carry a
`legacy-raw-db: policy=<name> capability=<intent> source_event=<hook>` marker
so audit logs can attribute the capability.

The current audited baseline is 166 raw DB callsites across 29 policy files.
Four nearby `legacy-raw-db` marker comments annotate existing escape-hatch
callsites. This baseline records the existing trusted-automation surface; it is
not permission for silent growth.

Static manifest enforcement now runs through
`scripts/check_policy_db_capabilities.py --no-silent-growth`. The check only
applies to policies with checked-in `policies/**/*.cap.yaml` manifests. It does
not change runtime policy execution or `src/engine/sql_guard.rs`; it makes drift
visible before runtime denial is introduced.

## Additional Protected Table Candidates

These tables should be reviewed before they are added to runtime blocking. They
are not blocked today because existing policies still use raw SQL for some
transitional flows.

| Candidate | Why it is critical | Short-term direction |
| --- | --- | --- |
| `agents` | Controls provider identity, Discord channel routing, prompt paths, review routing, and assignment state. Bad writes can route work or messages to the wrong actor. | Prefer `agentdesk.agents.*` typed reads; add typed mutation APIs before blocking writes. |
| `pipeline_config` | Defines pipeline stages, transitions, and automation flow. Bad writes can bypass review or strand cards. | Treat writes as configuration changes owned by pipeline APIs or migrations. |
| `kv_meta` | Stores live runtime overrides, cooldowns, migration markers, and policy bookkeeping. Bad writes can silently change behavior across restarts. | Prefer `agentdesk.kv.*`; split high-value keys into named typed facades before table-level blocking. |
| `dispatch_outbox` and delivery tables | Own outbound Discord/API side effects and retry state. Bad writes can duplicate, suppress, or misroute messages. | Keep writes behind outbox service APIs; only allow diagnostic reads in policies. |
| `sessions` and session activity tables | Own tmux lifecycle, provider resume state, and idle cleanup decisions. Bad writes can kill or orphan active work. | Route lifecycle mutations through session/recovery services before blocking raw writes. |
| `github_*` sync/cache tables | Feed issue/PR state decisions. Bad writes can cause stale or incorrect issue and PR state. | Keep policy access read-heavy; writes should come from the GitHub sync service. |

## Capability Manifest MVP

The first manifest should be declarative and audit-oriented before it becomes a
runtime denylist. Store it next to the policy as `policies/<name>.cap.yaml`.
Example:

```yaml
version: 1
policy: example-policy
trust: trusted-automation
source_events:
  - onCardCompleted
  - onTick
include_files:
  - policies/lib/<helper>.js
db:
  read:
    tables:
      - kanban_cards
      - task_dispatches
      - kv_meta
  write:
    tables:
      - kanban_cards.metadata
      - kv_meta
    guarded_targets:
      - task_dispatches
  raw_sql:
    mode: audited
    capabilities:
      - card_state_inspection
      - dispatch_tracking
    markers_required: true
exec:
  allow:
    - gh
    - git
http:
  loopback_only: true
session:
  kill: false
```

### Required Fields

| Field | Meaning |
| --- | --- |
| `version` | Manifest schema version. Start at `1`. |
| `policy` | Policy basename without `.js`; must match the file it describes. |
| `trust` | Must be `trusted-automation` for repo policies. Other trust levels are out of scope until untrusted policy loading exists. |
| `source_events` | Hook names or scheduler events that exercise the listed capabilities. |
| `include_files` | Optional repo-relative helper files whose raw DB callsites are runtime-reachable from this policy and should share the manifest baseline. |
| `db.read.tables` | Tables the policy can read through raw SQL or typed facades. |
| `db.write.tables` | Tables or table columns the policy can write directly or through typed facades. |
| `db.write.guarded_targets` | Guarded targets the policy must not mutate through raw SQL. |
| `db.raw_sql.mode` | `forbidden`, `audited`, `transitional`, or `legacy`. MVP defaults to `audited` for marker-based policies; `legacy` is only for policy-wide transitional access pinned by `no_silent_growth`. |
| `db.raw_sql.capabilities` | Named raw DB intents accepted for the policy. Marker-based policies must use one of these names in `legacy-raw-db capability=...`; `legacy` mode uses this as the explicit broad raw DB capability. |
| `db.raw_sql.markers_required` | Whether raw SQL callsites need the `legacy-raw-db` marker. |
| `db.raw_sql.no_silent_growth.callsites` | Expected `agentdesk.db.query/execute` callsite count for a manifest-enabled legacy policy. |
| `db.raw_sql.no_silent_growth.fingerprint` | SHA-256 baseline over the manifest-enabled policy's current raw DB callsites. |
| `exec.allow` | Executable names allowed through the policy exec bridge. |
| `http.loopback_only` | Must be `true` for policy HTTP calls. |
| `session.kill` | Whether policy code may request session termination. |

### Static Check Workflow

The CI/script guard is:

```bash
python3 scripts/check_policy_db_capabilities.py --no-silent-growth \
  --require-manifest policies/timeouts/active-monitor.cap.yaml \
  --require-manifest policies/review-automation.cap.yaml
```

`scripts/ci-script-checks.sh` runs the guard with those required first-rollout
manifests and the focused unittest suite.
For manifest-enabled policies, the check accepts raw DB callsites in two ways:

- A `legacy-raw-db` SQL comment inside the `agentdesk.db.*` call expression
  includes `policy`, `capability`, and `source_event`; the capability and source
  event must be declared by the manifest. Keeping the marker inside the SQL
  string makes the static check and runtime `policy.raw_db_audit` attribution
  see the same fields.
- The manifest uses explicit `db.raw_sql.mode: legacy` and its
  `no_silent_growth` count/fingerprint matches the current callsite set.

To add or intentionally change a manifest-enabled policy's raw DB surface,
review the policy diff, prefer migrating to a typed facade or adding a
`legacy-raw-db` marker, then refresh the manifest baseline with:

```bash
python3 scripts/check_policy_db_capabilities.py --emit-baseline
python3 scripts/check_policy_db_capabilities.py --no-silent-growth
```

The first rollout manifests are checked in for:

- `policies/timeouts/active-monitor.cap.yaml`
- `policies/review-automation.cap.yaml`

`review-automation` remains in `legacy` raw SQL mode with a pinned baseline.
`timeouts/active-monitor` has been migrated to typed timeout facades and now uses `forbidden` raw SQL mode, so any new `agentdesk.db.*`
callsite in that file fails the static check. This prevents silent growth in
the highest-risk policy files while keeping the runtime guard behavior
unchanged.

### Enforcement Plan

1. Add manifests for the highest-risk policies with `db.raw_sql.mode:
   legacy` and `db.raw_sql.no_silent_growth` baselines.
2. Add a static CI check that each manifest-enabled `agentdesk.db.*` callsite
   either has a complete `legacy-raw-db` marker or is covered by an explicit
   legacy raw SQL baseline.
3. Migrate hot paths to typed facades listed in `docs/policy-typed-facade.md`.
4. Flip individual policies or slices from `audited` to `forbidden` once typed
   facades cover their required behavior.
5. Add runtime manifest loading only after CI has made drift visible; runtime
   denial should follow the manifest instead of growing ad hoc regexes.
