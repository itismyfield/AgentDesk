# Durable campaign ledger

Campaigns use the existing server and its configured canonical PostgreSQL pool.
All nodes and dependency edges are one atomic revision. There is no local JSON
copy, session-bound owner, or restart replay. Execution handoff and managed
deployment verification have separate explicit opt-ins. After a
clear, compaction, quota stop, provider switch or server restart, load the same
campaign ID before doing more work. A `running` node is a saved checkpoint, not
proof that its old process remains alive: inspect its session and evidence before
resuming it. Session IDs are historical references and are not foreign keys to
ephemeral runtime sessions.

When a POST, PUT or PATCH commits a campaign with 850 or more nodes, the server
logs a warning and records a `campaign_node_limit_near` observability event once
per campaign. The warning stays suppressed across restarts and saves at 750 or
more nodes. Saving fewer than 750 nodes rearms it. Completed nodes count toward
the limit. A write that would retain more than 1,000 nodes still returns HTTP 400.

On an active campaign, PUT/PATCH and an hourly leader job remove completed or
skipped `land-*` and `dc-*` nodes whose last server checkpoint is more than 24
hours old.
A write that changes the node restarts that clock. Pruning happens under the
campaign row lock before enforcing the node limit. A dependency, node wait
(including the wait saved for an automatic close), or outstanding managed
deployment verification protects its node. Paused, planned, completed and
cancelled campaigns are not pruned.

The same transaction stores the new revision and a `campaign_land_nodes_pruned`
observability event. Its summary contains each removed ID, status, terminal
checkpoint timestamp (`completed_at`, the last node update while terminal),
and linked PR number (null if absent). The event is retained for 30 days by
default; the underlying GitHub PRs and commits remain the long-term evidence.

The `0121_campaigns.sql` migration creates the ledger and its revision history
through the normal server migration workflow. History is not append-only: each
write keeps only the newest 10 revisions of a campaign and destroys the rest, so
anything that must survive belongs in the current document or an external
artifact, never in an older snapshot. Every member of a cluster
must use its shared canonical PostgreSQL configuration. Database backups remain
the durability boundary; no dashboard cache is authoritative.

## API

All routes are under `/api` and use the same protected admin middleware as
`/settings`, including the configured server Bearer token.

| Method | Route | Result |
| --- | --- | --- |
| GET | `/campaigns?limit=100&offset=0` | `{campaigns: Campaign[], live, issue_drift, stale, limit, offset}`; latest updated first, limit 1–500; `view=summary` drops node `details`/`evidence`/`evidence_records`/`findings` and marks the campaign `nodes_partial: true` |
| POST | `/campaigns` | HTTP 201 `{campaign}`; optional client ID, otherwise UUID; existing ID returns 409 |
| GET | `/campaigns/{id}` | `{campaign, live, issue_drift, stale, launch_order, priority_stall, gates}`; missing ID returns 404 |
| PUT | `/campaigns/{id}` | `{campaign}`; requires `expected_revision`, replaces complete aggregate |
| DELETE | `/campaigns/{id}` | `{deleted: id, deleted_revisions: n}`; removes the campaign and its revision history; active campaign or unverified managed rollout returns 409, missing ID returns 404 |
| PATCH | `/campaigns/{id}/nodes/{node_id}` | `{campaign}`; requires `expected_revision`, updates only supplied fields of an existing node |
| POST | `/campaigns/{id}/deploy-check/events` | Explicit admin Bearer only; 202 `{accepted, duplicate, revision}`, 200 for an identical replay |
| GET | `/campaigns/{id}/history` | `{revisions: Campaign[]}`; the retained newest 10 revisions, descending; older ones are deleted, not archived |

`live` is the execution projection the ledger itself does not hold. For each node
whose `issue_url` is a GitHub issue that has a kanban card, it reports `card_id`,
`card_status`, the card's newest `dispatch_id`/`dispatch_type`/`dispatch_status`, the
`session_status` and `session_seen_at` heartbeat of the session holding that
dispatch, and the newest auto-queue `queue_status` (list: campaign id → node id →
status; single read: node id → status). A dispatch row can stay `dispatched` after
its session is gone, so only `running` claims work is happening now: any dispatch
on the card is `dispatched` and has a `turn_active` or `awaiting_bg` session with a
heartbeat inside the stale-turn grace window. The nullable `working_dispatch_id`,
`working_dispatch_type`, `working_session_id` (database ID as text),
`working_session_status`, and `working_session_seen_at` identify a matching pair,
preferring the freshest heartbeat. Newer pending or completed sidecars do not
hide older running work. The dashboard uses this pair for running labels and
session details; the existing dispatch/session fields retain their latest-record
meaning. `live` is computed on every read and never written back, so it can
disagree with a node's saved `status`.

`issue_drift` lists completed nodes whose linked issue github-sync last saw open
(list: campaign id → entries; single read: entries), each with `node_id`,
`issue_url`, `node_status`, `reason` and `observed_at`. `open_issue` means the node
was completed while the issue stayed open (for example a bundle PR that only
mentions `(#N)`); `changed_after_auto_close` means the issue reopened after an
automatic close but a person had changed the node, so it was left alone. The
server never closes the issue; that is a decision for a person.

Campaign fields: `id`, `title`, `description`, `status`, `round`, `revision`,
`auto_queue`, `nodes`, `created_at`, `updated_at`. `auto_queue` defaults to false;
a POST or PUT that omits it keeps the stored value, so older writers cannot turn
it off by accident. Status is `planned`, `active`, `paused`,
`completed`, or `cancelled`. Round is a positive integer; revision starts at 1.

Node fields: `id`, `title`, `status`, `stage`, `phase`, `group`, `round`, `assignee`, `session_id`,
`provider`, `dependencies`, `issue_url`, `pr_url`, `head_sha`, `evidence`,
`next_action`, `blocker`, `summary`, `benefit`, `post_merge_hold`, `details`, `acceptance`, `findings`,
`evidence_records`, `wait`, `due_at`, `checks`, `updated_at`, and the server-owned `phase_entered_at`, `attempts`, `auto_closed_from` and `issue_drift`. Status is `pending`, `running`, `blocked`, `completed`, `failed`, or
`skipped`. Stage is a separate free-text workflow label. Optional scalar fields
may be null; arrays default to empty. `details` defaults to an empty string.
`phase` is the structured workflow step, one of the values below or null;
any other value is refused (400 on PATCH, 422 on POST/PUT). Documents written
before it existed read it as null. It is independent of the free-text `stage`.

| `phase` | 단계 |
| --- | --- |
| `design` | 설계 |
| `implement` | 구현 |
| `review` | 리뷰 |
| `repair` | 수리 |
| `landing_prep` | 착지 준비 |
| `ci` | CI |
| `deploy_check` | 배포 확인 |

The server sets `phase_entered_at` to the checkpoint time in UTC when a node
starts with a non-null phase or enters a different non-null phase. Saving the
same phase or editing other fields preserves the timestamp. Clearing the phase
clears the timestamp. Older nodes without a timestamp return null until the
next phase entry. POST and PUT ignore client-supplied timestamps.

`attempts` is null until entering a structured phase establishes a count. Older documents
that lack a count also read as null. A recorded 0 means no repair legs have been
counted, and clearing `phase` preserves the count. Every write that moves `phase`
into `repair` from any other value (including null or a new node) adds one. Writing
`repair` again while it is already `repair` does not. A writer marks the start of a repair leg
by setting `phase: "repair"`; to count a second leg, the node must leave `repair`
first (for example to `review`). PUT ignores a client-supplied count. PATCH rejects
the field.
`group` is an optional, caller-supplied organizational label independent of
stage and status. Surrounding whitespace is trimmed; blank, null or omitted
values become null (unclassified). Existing documents without this field stay
unclassified; no group is inferred from titles, stages, or statuses. Group
changes use the same revision CAS and durable history as other node changes.
`summary` (one-line plain-language gist) and `benefit` (expected effect once done)
are optional text for the dashboard's first screen; documents written before they
existed read them as null, and writers that omit them are unaffected.
`post_merge_hold` names work left after the merge (deploy, observation); while it
is set, a closed issue does not complete the node, and the dashboard shows the
node as on hold. Clear it when that work is done.
Evidence records contain a required `summary` and optional `command`, `result`,
`head_sha`, `recorded_at` (RFC3339), and `references` (string array).

Store enough acceptance criteria, findings, evidence summaries and next actions
in the ledger for another session to resume without reading a temporary file.
URLs and paths may supplement this information. They must not be its only copy.
Keep long raw logs in artifacts and preserve their conclusion and revision here.

PUT uses campaign-wide optimistic concurrency. Read, modify the needed fields,
then send the full document with its observed revision in `expected_revision`.
Read it from `GET /campaigns/{id}`, never from a `view=summary` list: written back,
a summary node clears the fields it left out, and a document still marked
`nodes_partial: true` is refused with 400.
On 409, reload and reconcile; do not blindly resend a stale document with a new
revision. Nodes omitted from PUT are removed from the current DAG, but remain in
revision history. Both the current aggregate and history commit in one database
transaction. Node timestamps are generated by the server and preserved when the
node content has not changed. Caller-supplied read-only timestamps are ignored.
Only `DELETE /campaigns/{id}` removes history, together with the campaign itself;
no API deletes individual revisions.

Duplicate node IDs, duplicate/missing dependencies, self edges and cycles return
400 before writes. A completed campaign must contain nodes, all completed or
skipped. The API validates structure, not the truth of a claimed test result;
callers must verify their evidence before marking work complete.

## Updating one node

Send `expected_revision` and the node fields to change to
`PATCH /api/campaigns/{id}/nodes/{node_id}`. The server loads the full canonical
campaign before merging, so a revision read from a summary list is sufficient:
omitted fields retain their stored values, including details and evidence.
Except for expired landing nodes pruned as described above, other nodes and
campaign fields remain unchanged. Node `id`, timestamps,
`attempts`, `auto_closed_from` and `issue_drift` are read-only; unknown fields return 400.
PATCH returns 422 for `phase_entered_at`, even when the supplied value is null.
The `nodes_partial` marker belongs to whole-document PUT, not the node PATCH body.

`expected_revision` must equal the revision of this initial full read;
a mismatch returns 409 before merging or saving.

Arrays replace the entire field. Explicit `null` clears optional scalar fields
to null, array fields to `[]`, and `details` to an empty string. Required node
`title`, `status`, `stage` and `round` cannot be cleared; null returns 400.
Omitting `expected_revision` or supplying it with the wrong JSON type returns 422.

PATCH uses the same full DAG validation, revision CAS and history transaction
as PUT: a success increments the campaign revision once and stores one complete
snapshot, subject to the newest-10 retention policy. Missing campaign/node returns
404; stale revision returns 409; missing/duplicate dependencies, cycles and invalid
node values return 400 without saving. Concurrent PUT and PATCH with the same
revision cannot both succeed. On 409, reload and reconcile the intended fields.

```sh
curl -X PATCH -H "Authorization: Bearer $ADK_AUTH_TOKEN" -H 'Content-Type: application/json' "$ADK_URL/api/campaigns/release-a/nodes/review" -d '{"expected_revision":1,"status":"running"}'
```

## Issue sync

Each github-sync cycle (`github.sync_interval_minutes`) makes the nodes of active
campaigns follow the GitHub issue in their `issue_url`, whether or not the issue
has a card. Issues outside the synced issue list, and every issue whose node may
change, are read by number together with the closing event.

- Closed as completed → `completed`; closed as not planned or duplicate →
  `skipped`, with stage `완료: 이슈 닫힘 자동 반영` / `건너뜀: 이슈 닫힘 자동 반영`.
  An evidence record names what actually closed the issue (the closing pull
  request or commit, or the person who closed it by hand) and when. Nodes with
  `post_merge_hold` or `phase: deploy_check`, and nodes already completed or
  skipped, are left alone.
- `auto_closed_from` records the previous status, stage, time, wait and deadline.
  On reopen, the next sync restores the status and stage. A blocked node also
  gets its original wait and deadline back, even if the deadline was cleared
  during the close. If a person changed the status or stage after the automatic
  close (even back to the same values), sync keeps the edit and reports
  `changed_after_auto_close` in `issue_drift`. A node a
  person reopened is not closed again for the same closing.
- `auto_closed_from` and `issue_drift` are owned by the server: PUT and POST
  ignore them and keep the stored values, and both are dropped when the node's
  `issue_url` changes.
- The server writes under the same row lock and revision fence as PUT, so a
  writer that read an older revision gets 409 and must reload. A node written
  after the issue was read waits for the next cycle. Paused, completed and other
  inactive campaigns are not touched, including reopen recovery.
- Only a read by number made after an `issue_drift` report clears it once the
  issue is closed; the synced issue list never does. When GitHub answers without
  one of the issues, its listed state can still raise `issue_drift`, but the
  node's status does not change.
- A failed GitHub read leaves those nodes unchanged for that cycle. The sync
  response carries `campaign_nodes` (`changed_nodes`, `deferred_nodes`, `errors`,
  `fetch_errors`) and `campaign_nodes_failed`; the periodic sync logs the failure
  and counts the cycle as failed. `deferred_nodes` alone is not a failure.

## Wait, due_at, checks and stale (설계: #9061)

Apply migration `0233_campaign_node_plans.sql` on the shared database before
writing plans. It leaves existing documents readable and requires every node
in a new or rewritten document to include `wait`, `due_at` and `checks`.
Automatic close records must also include `due_at`. During a rolling upgrade,
PostgreSQL rejects writes from older HTTP or GitHub sync processes that omit
these keys. Upgrade both hosts before resuming campaign edits and sync.

The contract is
[docs/design/9061-issue-state-single-node.md](design/9061-issue-state-single-node.md).

The nodes of `open-issues-dag-20261025` become the only record of an issue's
state. Conditions are typed node fields, never free text in `blocker` or `stage`:

- `wait` `{kind, ref}` — what a `blocked` node waits for. `kind` is `node` (a
  node id of the same campaign), `issue` (a GitHub issue URL), `deploy` (a commit
  SHA), `decision` (a Decision request UUID), `time` (RFC3339) or `human` (one
  line naming who unblocks it). Dropped on save once the node is no longer blocked.
- `due_at` (RFC3339) — when the node must reach its next state.
- `checks` `[{kind, cmd, due_h}]` — post-deploy checks of a `phase: deploy_check`
  node; `kind` is `ci`, `log`, `api`, `e2e` or `human`, `due_h` is 1–720 hours.

A write that makes a node `blocked` must carry `wait` and `due_at`; one that moves
it to `deploy_check` must carry `head_sha` and at least one check (a missing
`due_at` becomes now plus the largest `due_h`). Both return 400 otherwise. Nodes
already stored as blocked are not refused when the document is saved again. Issue
sync does not complete a `deploy_check` node when its issue closes.

`GET /campaigns` adds `stale`, computed on every read and never written back,
like `issue_drift`. `stale.nodes` maps campaign id to the non-finished nodes of
active campaigns with `reasons`: `overdue` (past `due_at`), `wait_satisfied`
(blocked while its `node` wait is completed, its `time` wait has passed, or its
`issue` wait names an issue missing from a complete open-issue list that
github-sync read after the node was last written, or its `decision` wait is
approved as described below; `human` and a `deploy` wait without managed
verification surface only through `due_at`), `wait_rejected` (its bound
`decision` wait was answered by the owner with another option or closed without
a choice) and `blocked_without_wait` (blocked without `wait` or `due_at`, from documents
written before the fields existed). Each entry carries `node_id`, `issue_url`,
`status`, `phase`, `due_at`, `wait` and `reasons`.

A `decision` wait is satisfied only by a request asked with `campaign_wait`
`{campaign_id, node_id, phase, head_sha, attempt, approve}` (`POST /decisions`).
The binding must equal the node's current campaign, id, `phase`, `head_sha` and
`attempts` (null counts as 0), the final choice must be the option whose key is
`approve`, and the chooser must be the current `discord.owner_id`. Another option
chosen by that owner, or a close without a choice, yields `wait_rejected`. An
opinion, a choice by anyone else, a request without a binding, or a node without
`phase` or `head_sha` yields neither. Ask first, then block the node with the returned request id;
an approval neither changes the node's status nor launches anything.
Saving the blocked node copies its `due_at` to the bound request's `expires_at`,
and a later save with another `due_at` moves it. A request whose binding
equals its already blocked node starts with that node's future `due_at`. An unanswered request
past `expires_at` is closed as `기한 만료`, which yields `wait_rejected`.

Each github-sync cycle also reads up to 1000 open issues per repo into
`github_open_issues` and records the read time in `kv_meta` under
`github_sync.open_issues_refreshed_at:<owner/repo>`. A read that fails or returns
the full 1000 changes neither the list nor the time.
`stale.open_issues_without_node` lists the open issues of repos that active
campaign nodes link to which no unfinished node of any active campaign links;
`finished_nodes` names the completed or skipped nodes that do. It is computed
over all active campaigns regardless of `limit`/`offset`.
`stale.open_issues_refreshed_at` maps each of those repos to its last complete
read. `GET /campaigns/{id}` returns that campaign's node entries as `stale`.

## Node priority and launch order (#9061 s4)

The editable node fields are `priority` (`"0"`, `"0'"`, `"1"`, or `"2"`) and
`roi` (an integer from 0 through 100). Both default to null. POST, PUT and PATCH
accept these values or explicit null; null clears the field and omission keeps
the stored value. Other values return a structured 422. Historical nodes that
predate these fields are treated as unassigned.

`GET /campaigns/{id}` returns `launch_order` with `node_id`, `priority`, `roi`,
and `newly_unblocked`. Only an active campaign's pending nodes with every
required dependency completed or skipped and no wait, repair, or deploy/merge
hold appear. A finished card does not release a dependency. Each candidate's
`newly_unblocked` counts direct pending children that would become ready if
that candidate alone completed; children with another unmet dependency or
their own hold do not count.

Order is slot `0` → `0'` → `1` → `2` → unset, then ROI descending (null after
zero), direct release count descending, and node ID ascending. `priority_stall`
uses that same order over the existing stale entries for nodes with explicit
priority, retaining their reasons and adding the three rank fields. Neither
projection writes the ledger or changes auto-queue scheduling. Both are
included when hashing the detail GET's ETag and rejected as write fields.

`gates` lists every node that has dependencies or waits for a person, in ledger
order. `required_inputs` are its dependencies and `satisfied_inputs` the ones
that release it under the `launch_order` rule, so a finished dependency with an
open hold or repair is still missing. `awaiting_human` is true while an active
campaign's node is blocked on `human`, or on a `decision` that is neither
approved nor rejected. A paused campaign still lists its inputs but waits for
nobody. `gates` is part of the same ETag and never written to the ledger.

## Managed verification after an approved rollout

A node opts in by saving `phase: deploy_check`, `status: blocked`, the full
40-character merged `head_sha`, `wait: {kind: deploy, ref: <same SHA>}`, a
future `due_at`, a `deploy_target` and checks with an explicit `probe`.
A target is a configured instance ID or `cluster`, which freezes the
coordinator and configured trusted peer IDs at arm time. The server refuses
a missing administrator identity, invented target, malformed or duplicate
probe, independent post-merge hold, or plan without a deadline. Legacy
checks with no `deploy_target` are still stored without automatic execution.

| `kind` | `probe` | Accepted evidence |
| --- | --- | --- |
| `ci` | `main_ci` | GitHub CI Main, exact running release SHA on `main` |
| `api` | `health_detail` | Authenticated detailed health on each expected boot |
| `log` | `fail_closed_warn_rate` | The existing bounded deploy smoke sample for each host |
| `e2e` | `relay_round_trip` | An actual E-1 result for the exact gateway boot; skipped tests are not results |
| `human` | `human` | The same administrator-only route with the attempt ID, verdict and evidence reference |

`cmd` remains a description; the server does not run commands or trigger
a deployment or an E2E run. The release driver can publish a
`deploy_complete` event by setting `AGENTDESK_CAMPAIGN_LEDGER_ID` to the
existing campaign ID on its normal approved invocation. It only sends
after all selected legs reach the existing successful deployment verdict.
The event binds a rollout ID, release SHA, start time, target, and each
target's previous and new boot and staged binary digest. The receiver
independently reads only trusted endpoints and checks GitHub ancestry for a
release containing more than one merge. A missing digest, stale boot,
partial host set, or mismatched SHA does not advance the ledger. Reporting
failure is not a deployment failure. No event sends raw logs or credentials
to the ledger; authentication uses the already configured local server token.

Checks have absolute deadlines from accepted deployment evidence. The
worker uses a short, durable claim, reads fixed witness sources outside
the database lock, then settles only that exact live attempt, rollout and
claim. Same-event replay is safe, a conflicting or late attempt is rejected,
and a restarted verifier can reclaim an expired lease. The first definite
failed check enters repair once. Missing evidence remains open or overdue;
expiry is not success. Only all passing checks complete the node and make
dependents eligible. Linked issue closure does not bypass the verification
gate, and the server does not close GitHub issues.

The route accepts at most 32 KiB. Missing/invalid Bearer is 401, malformed
witness or probe is 422, and stale/conflicting plans or evidence are 409.
The existing ledger revision/history storage is used; no parallel
verification queue, ledger file or migration is needed.

## Dashboard navigation

The first screen leads with running, then blocked, tasks as cards (running follows
the "Running now" rule below): gist (`summary`,
else the title), a seven-step bar (investigate → design → implement → review → fix →
merge → deploy check) inferred from the free-text `stage` by the stage keyword
written first (unmatched stages show their short text) (`phase` is not read by the dashboard yet), `benefit`, and `blocker`
when present. Other statuses appear as counts that expand into a list. Commits,
evidence and findings stay in the task details.

Below it, the campaign view is a compact, collapsible list organized by the stored
`group`, intended for campaigns with hundreds of issues. Group labels describe
work areas; they are independent of workflow stage and status. Missing labels
remain ungrouped rather than being inferred from titles. Search and status/group
filters narrow the list without changing the canonical DAG or completion counts.

Select a task to inspect its session, review round, evidence and next action.
Connections first summarizes relationships between groups, then provides a focused
task dependency view rather than a miniature rendering of the entire campaign.
Aggregated group relationships can be cyclic even when the task DAG is acyclic.
The task view shows direct predecessors and successors across groups and filters,
with explicit omitted counts and a complete connection list for high fan-in/out.
The saved `running` status remains a checkpoint, not a live process-health signal;
the list row and task details show the `live` card, dispatch, session and queue state
beside it. "Running now" counts nodes saved as `running`, plus nodes not saved as
completed or skipped whose `live.running` is true.

## CLI usage

Use the existing `curl` and `jq` tools. Set `ADK_URL` to the canonical server
base URL and `ADK_AUTH_TOKEN` from the configured admin token without printing it.
The following request creates a stable campaign ID:

```sh
curl --fail-with-body --silent --show-error \
  -H "Authorization: Bearer $ADK_AUTH_TOKEN" \
  -H 'Content-Type: application/json' \
  "$ADK_URL/api/campaigns" --data-binary @- <<'JSON'
{
  "id": "session-continuity", "title": "Durable session continuity",
  "description": "Preserve reviewed progress across sessions and quota interruptions.",
  "status": "active", "round": 1,
  "nodes": [
    {
      "id": "implement", "title": "Persist canonical checkpoints",
      "status": "running", "stage": "implementation", "round": 1,
      "group": "Backend",
      "assignee": "backend", "session_id": "current-session", "provider": "codex",
      "dependencies": [], "issue_url": null, "pr_url": null,
      "details": "Write the DAG and revision history in one PostgreSQL transaction.",
      "acceptance": ["A stale concurrent writer receives HTTP 409"],
      "findings": [], "evidence": [], "evidence_records": [],
      "next_action": "Run the concurrent-write integration test and record its command, result and HEAD."
    },
    {
      "id": "review", "title": "Review durability evidence",
      "status": "pending", "stage": "review", "round": 1,
      "group": null,
      "dependencies": ["implement"], "next_action": "Review the implementation evidence after it is completed."
    }
  ]
}
JSON
```

Read the authoritative checkpoint at the start of every replacement session:

```sh
curl --fail-with-body --silent --show-error \
  -H "Authorization: Bearer $ADK_AUTH_TOKEN" \
  "$ADK_URL/api/campaigns/session-continuity" | jq '.campaign'
```

A read-modify-write operation that saves a quota pause with a fenced revision:

```sh
curl --fail-with-body --silent --show-error \
  -H "Authorization: Bearer $ADK_AUTH_TOKEN" \
  "$ADK_URL/api/campaigns/session-continuity" |
  jq '.campaign | .expected_revision = .revision | .status = "paused" |
      (.nodes[] | select(.id == "implement")) |=
      (.status = "blocked" | .blocker = "Provider quota exhausted" |
       .next_action = "Resume the recorded validation command with a new session; inspect evidence before rerunning side effects.")' |
  curl --fail-with-body --silent --show-error -X PUT \
    -H "Authorization: Bearer $ADK_AUTH_TOKEN" \
    -H 'Content-Type: application/json' \
    "$ADK_URL/api/campaigns/session-continuity" --data-binary @-
```

Completion, stage changes, review rounds and reassignment follow the same PUT
contract. The ledger does not automatically infer completion from transcript
length, session exit, a stopped process, or provider quota events.
