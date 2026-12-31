# TUI O writer canary runbook

This runbook covers a fresh Claude TUI channel selected for the
[O writer](tui-o-writer-channels.md) before its first prompt. The O writer is built in. An explicit
empty selection (`all_tui: false`) or `late_adopt: false` refuses startup while a TUI binding
exists. A non-empty writer list must cover every TUI binding, except a committed channel kept by
the preferred node on its own restart (every node without clustering).

The canary uses Claude's first-turn adoption path. For a channel that already holds output, use
the historical adoption checks in §3.1. Writer activation and turn-mode confirmation are
separate gates. Historical code coordinates below refer to
`945aac2668ce010b92053fdb39f541ae51629e20`; recheck them for the deployed build.

Managed drain is not implemented, and #7651 removed the older relay (called Legacy in log lines), so
there is nothing to hand a channel back to. The canary is one way: a canary channel is never removed
from the list and never added again. The next canary uses a different new channel.

## 1. Pick the channel

Use a Discord channel created for the canary. On the gateway node all of these must hold, or the
channel is not adopted:

- The first canary channel is registered in `agents[].channels` with a Claude TUI runtime.
- The gateway node is the canary's O home. Without clustering every node qualifies. In a cluster,
  each node needs `cluster.instance_id` for a non-empty selection. On the canary node it must match
  the first nonblank value among `agents[].channels.*.o_home`, `agents[].o_home` and
  `cluster.gateway_preferred_instance_id`. The preferred ID is optional when all selected channels
  have a channel or agent home, subject to the agy restriction below.
- Both explicit lists and `all_tui` accept `agy` and `antigravity` without checking runtime. In a
  cluster, any agy binding with an effective `o_home` rejects startup if the preferred ID is missing
  or different, even for a binding outside the selection. Use Claude TUI for this first canary.
- The provider's gateway runs on a node with the PG gateway lease. Without PG the channel is held.
- `intake_outbox` has no `pending`, `claimed`, `accepted`, `spawned` or `dispatched` row for it.
- `sessions` has no live row for it owned by another node (`status` other than `disconnected` or
  `aborted` with a different `instance_id`).
- There is no `/node` override for the channel and its agent has no `default_execution_node_id`.
- There is no pending TUI-direct start for the channel
  (`<runtime_root>/discord_tui_direct_pending_start`).
- `<runtime_root>/o_store/<channel>` does not exist.

For the fresh Claude canary, start with no transcript bound to the channel. Keep it quiet while
applying the configuration. Other channels may keep working during live writer reconciliation; use the managed restart path for settings that require it.

## 2. Apply

1. Register the Claude TUI binding in `agentdesk.yaml` on every node. Keep the default writer
   selection or include every TUI binding's channel ID in `tui_o.writer.channels`. Keep
   `tui_o.writer.late_adopt` enabled. All nodes must carry the same bindings and writer selection.
   The writer membership is live: wait for the changed input channels to become idle and the new policy to be applied.
   Separately select this channel in `tui_o.turn.channels`, keeping `tui_o.turn.all_owned: false`
   for the single-channel run. Its default is an empty list with `all_owned` unset, which selects
   every owned channel, so a single-channel run must name the channel and set `all_owned: false`. Verify the effective boot selection on every producer
   (`TurnConfig` in `src/services/tui_o/turn_mode.rs`).
2. If transcript turn selection or another restart-required setting changed, use the managed restart path on the gateway node. A writer-list change alone does not require a restart.
3. Apply and verify the same effective selection on each standby or runner node; restart through the managed path only where needed for restart-required settings.
4. Verify the O home owns the gateway lease, then send one marked Discord prompt (§5). The first
   prompt creates the transcript binding. The writer can adopt the new binding before any
   body is sent. Confirm the binding and the writer's `init` (§3) before sending another prompt.

Every TUI channel is selected by default: `tui_o.writer.all_tui` unset with `tui_o.writer.channels`
empty or absent selects them all, as does `all_tui: true`; a file with `all_tui: true` and a list
refuses to load, and `all_tui: false` with no list refuses startup while any TUI binding exists. Every binding in
`agents[].channels` that resolves to a Claude or Codex TUI is selected and the rest are skipped.
Apply the same file on every node. Writer selection is taken from the validated bindings and reconciled live when the affected input channels are idle. A selected channel still has to pass the adoption checks in §1 or
§3.1.

Every node must keep an adopted channel selected for as long as it exists. If a non-empty list
drops a committed channel (`<runtime_root>/o_store/<channel>/init` or an entry in `o_era`), only
the preferred node retains it on restart, or every node without clustering. A non-preferred
`o_home` does not retain an omitted channel. Other nodes refuse startup if the omission leaves
a Claude or Codex TUI binding uncovered. An explicit empty selection (`all_tui: false` with no
list) refuses startup on every node with a TUI binding, committed channels included.

If a node logs `[tui_o] committed channel missing from writer selection` and `/api/health` shows
`tui_o:selection_missing:<channel>`, the channel is still on O but its selection is wrong:

1. Put the channel back in the selection (the list, or a TUI binding under `all_tui`) on every
   node, so every node selects the same set again. Do not delete its store.
2. Wait for each node to reconcile the corrected selection. Do not restart a standby with a list that still leaves its TUI bindings uncovered.
3. Verify the effective selection; if reconciliation cannot apply the policy, it keeps the previous selection.
4. A `tui_o:selection_missing:<channel>` reason that is already raised stays until that process
   exits, even after the selection is corrected. Once every node has the corrected selection, do a
   managed restart of the node that reports it and confirm that the reason is gone.

A startup refused with `o_store: channel <id> is not registered` or `is not TUI` means a committed
channel lost its TUI binding. Restore the binding; do not delete the store to get past it.

## 3. Confirm activation

These checks establish writer activation. Turn mode also requires effective turn selection.
Check the channel's `turn_presence` status; an `init` alone does not confirm turn mode.

- The release log has `[tui_o] writer host created the channel's init` for the channel, once.
- `<runtime_root>/o_store/o_era` exists (first canary only) and
  `<runtime_root>/o_store/<channel>/init` exists and lists the current transcript with
  `delivery_start` of 0 for the fresh Claude source. Historical adoption uses the verified
  transcript boundary described in §3.1.
- The release log has no `[tui_o] writer host held the channel` or `left the channel to Legacy`
  line for the channel, and `/api/health` has no `tui_o:halted:<channel>` or
  `tui_o:released:<channel>` reason. `tui_o:paused_no_gateway:<channel>` is
  expected only until the gateway lease is owned.
- The next restart logs no new init line: the stored init is recovered, never written again.

Activation waits, without a hold, until the gateway lease is owned; facts read while the lease was
lost are read again once it is owned. With clustering it uses `cluster.instance_id` and stops if
the cluster bootstrap published another id; without clustering it waits up to 10 seconds for the
published id and stops with `this node's instance id is not published yet` otherwise.

When activation stops, the log line and the health reason name why, for example
`first activation: 1 open intake rows`, `adoption held: <reason>` (§3.1) or, for Codex,
`first activation: source ... already holds N bytes`.
A stop before any store write releases the channel as `tui_o:released:<channel>`: it has no writer
in this process, nothing else posts for it, new input is refused or kept queued with
`o_writer_not_ready`, and the deploy health gate does not block on it. A stop after a store write
holds it as `tui_o:halted:<channel>`: output stays withheld and deploys block. Do not delete store
files or edit the list to retry. Leave the channel in the list. A Claude channel released before any
store write is judged again at the next restart (§3.1); otherwise start again with another new channel.

A held store is never initialized again: an era channel whose `init` is missing or damaged, an
`init` without `o_era`, or a channel directory without `init` all hold.

### 3.1 A channel whose transcript already holds output

A selected channel can adopt a transcript already named by its binding log. Historical adoption
pins a readable closed EOF, does not repost earlier bodies, and never asks the old relay for its
cursor, frontier or delivery history.

- For an existing Claude transcript, `src/services/tui_o/writer/adoption.rs` (`pin`) checks that no
  binding is pending and the current transcript has no open turn. Earlier sources are pinned newest
  first, within 64 sources and 128 MiB of past-source bytes. Inspect the actual pinned set.
- Late adoption captures the binding sequence and send counts. For a pre-existing Codex rollout,
  `src/services/tui_o/writer/late_adopt/codex/eof.rs` requires a strict read of the named session
  through its own closed turn. A fresh admitted rollout takes its existing first-input path instead.
  Verified Claude child launch and explicit resume proofs retain their own start position.
- Before writing `init`, the writer rechecks the binding and pinned file and requires its gateway
  ownership, intake, no pending TUI-direct start, and send fence. A source that is still open,
  changed or not verified is held. A different node or node override is a final blocker.
- A deferred host wakes on binding changes or the existing five-second check. Elapsed time does not
  settle a turn or authorize adoption. The old rehydrate, quiet-window, and 40/80-minute stall
  handoff rules no longer apply.

#### Checks before expanding selection

Before editing the list, run both cross-node checks below by hand and keep their output in the lane
log. If either fails, stop the expansion; neither may be skipped.

1. Panes (F4): on every node, list the tmux sessions and the Legacy binding for each channel being
   added. A pane for it on any node other than the O home stops the expansion.
2. Selection (F5): compare writer and turn selections, channel bindings, channel and agent
   `o_home` values and `cluster.gateway_preferred_instance_id` across nodes. Check each node's local
   `cluster.instance_id` and the home relationship; local IDs need not be identical. Refuse the deploy if any node's list drops a channel
   another node selects. After reconciliation, and after a managed restart of any node that already raised the reason, every channel with `<runtime_root>/o_store/<channel>/init`
   on the O home must still be in its selection: the home has no `tui_o:selection_missing` reason.

Confirm as in §3. For historical adoption the channel's `init` lists `delivery_start` at the
verified EOF for each pinned transcript. Fresh and verified resume paths use their own boundary. Unpinned history is not covered by these entries: a later bind to an
unpinned source holds it Pending (`src/services/tui_o/writer/past_bind.rs`). Replace these
manual checks with the automated check once it lands.

## 4. Emergency stop

When output must stop without a drain, stop the provider's gateway process through the managed
stop path. Shutdown closes the O ownership gate before the gateway lease is released, so no new O
POST starts; in-flight results are settled from the O ledger on the next start.

- Keep the channel selected on every node and do not change the selection (the list or `all_tui`)
  while stopped. An omitted channel can block startup even on its configured home (§2).
- A node other than the canary's O home cannot adopt it. If it takes the gateway lease it holds new messages
  for the canary with `served only on O home <id>`; keep no TUI session for the canary there,
  since nothing posts such a session's output.

## 5. Observe

The N1 turn canary was dropped and its manifest, producer and 50-turn oracle tooling removed.
Post marked prompts in the canary channel from your own Discord account, for example
`Reply with exactly [E2E:CANARY:<RUN_ID>:1]`, one or more turns each with its own marker. The
comparison counts your Discord message as the input; prompts sent through `/turn/start` (as the
E2E driver's `send_prompt` does) leave no Discord input and read as `lost`. Do not use the E2E
driver here: its default run includes E-50 (`!clear`) and its reset cancels the turn and clears the
queue. Then compare that run's markers in the native transcript and Discord read-only:

```sh
python3 -m scripts.e2e.tui_relay.source_compare --channel-id <CHANNEL_ID> --run-id <RUN_ID>
```

Require exit 0. Evidence without markers exits 2; a `missing_relay`, `lost` or `duplicated`
verdict exits 1 (`scripts/e2e/tui_relay/source_compare.py:152–171,315–358`).

## 6. Forbidden during the canary

- Removing the canary channel from the list, or adding a removed channel back.
- Emptying the selection, or turning `all_tui` off, once a channel it selected was adopted.
- Deleting `o_store`, `o_era` or a channel directory. A fully deleted store cannot be told apart
  from a first install; restore it from an external backup instead.
- Running nodes with different lists.
- Deploying an external binary (`AGENTDESK_DEPLOY_BINARY`) whose `agentdesk build-info` reports
  `o_tui_writer` or `o_ledger_operator_resume` as `true` or unknown (no `build-info`, missing
  field), or rolling back to a build whose manifest does not record `o_tui_writer` as `true`
  while the installed binary reports `o_tui_writer` as `true` or unknown. The deploy script
  refuses both. An artifact that reports both switches as `false` is deployed as before.

## 7. Recover a piece Discord refused

A POST refused with 400, 403 or 404 blocks the channel's O output with a `Blocked` alarm.
The operator status and approval CLI was retired (#7266). Fix the refusal's cause and use
ordinary `/clear` to start a fresh session. The blocked piece stays in the retained ledger;
`/clear` does not approve or retry that piece. Existing durable approvals remain readable.
Do not edit the ledger to bypass a hold.

If `o_store/operator_resume.floor` exists, deployment rejects source or rollback targets
whose `agentdesk build-info` lacks `o_ledger_operator_resume: true`; the retained approval reader
still requires it.

Re-post runs automatically for eligible gateway writer channels; it has no configuration switch or
separate channel allowlist. Old `tui_o.repost` settings are ignored. An uncertain original is only
re-posted after two complete absence checks, within the existing three-send budget. Stop the
writer/host to quiesce its requests; a request that already left may finish.

A re-post turn reports retained uncertain backlog with
`[tui_o] re-post backlog retained`: `channel`, `count`, and `pieces` contain the serial, unit key,
piece index and reason, without the payload. The sidecar marks each serial before the log is
emitted; repeated turns, sidecar reopening and later activations do not repeat that report.
These pieces do not enter the shared re-post budget and are not automatically re-posted.
`[tui_o] re-post backlog report failed` blocks that re-post turn until the sidecar can be reopened
and the report recorded. A missing log line is not proof of an empty backlog: a serial may already
be marked reported, or the reporting step may have failed.

## 8. Roll back after re-post activation

An older binary that cannot read the `not_sent` ledger tag stops the channel writer with ledger
damage if it encounters that tag. A binary that reads the tag but predates #7651 allows one counted
retry record per piece, so it stops the channel on the retry recorded after a `not_sent` retry; the
check below refuses it as an older binary too. Stopping the host must be followed by request completion and
writer quiescence: a request waiting after HTTP 429 can still append `not_sent` while stopping.
Follow these steps in order before selecting that older binary:

1. Stop the affected writer hosts.
   Establish the complete list of channels whose writers have run re-post, including channels no
   longer selected for writer activation. Stop those hosts on every target node and keep them
   stopped through the rollback decision. Keep shared grants, receipts, sidecars and ledgers.
2. Wait for in-flight requests and writer quiescence.
   Wait for existing requests to end and their terminal ledger appends to complete, then confirm
   the affected writer tasks have ended and joined with no ledger writes still possible. An HTTP
   in-flight count of zero alone does not prove writer quiescence. Keep the writers quiescent from
   the ledger inspection through the decision; do not restart them between those steps.
3. Inspect all activated channel ledgers.
   Read every ledger in the complete activation list at
   `<runtime_root>/o_store/<CHANNEL_ID>/ledger.jsonl`, using the runtime root that holds that channel.
   Run this check for each ledger and retain every result:

   ```sh
   rg -n '"type"[[:space:]]*:[[:space:]]*"not_sent"' '<runtime_root>/o_store/<CHANNEL_ID>/ledger.jsonl'
   ```

   Exit 0 means the tag is present; exit 1 means it is absent in that file; exit 2 or higher means
   the read failed. One tag-free file is not evidence for the other activated channels. Confirm
   each ledger was read completely and that every channel in the activation list was checked.
4. Decide whether the older binary may run.
   REFUSE the older binary if any ledger contains `not_sent`, any ledger cannot be read completely,
   or the full activation list cannot be established. Only complete, successful reads with zero
   `not_sent` tags across all activated ledgers allow this reader compatibility check to pass.
   The existing O writer rollback restrictions in §6 and operator-resume floor in §7 still apply.
   Stopping does not remove existing tags. Do not delete or automatically convert `not_sent` records,
   or infer conversions from old Prepared/NotFound records. Keep a binary that supports the tag
   until a separately verified compatible recovery procedure is available.

This is a manual rollback procedure. A re-post rollback preflight in `scripts/deploy-release.sh`
is follow-up work and is not implemented here.

## 9. Resolve an unseen resume boundary

An in-session resume can bind a transcript the O writer has never seen. If that source has no
stored cursor or rotation link and no verified parent, its boundary is `Pending { candidates: [0] }`
and the writer raises `BoundaryPending`. The candidate `0` is not an approved delivery start.
While Pending, the source spools both history and new output but posts neither; its spool is
ineligible for GC. The alarm appears in `/api/health` as `tui_o:boundary_pending:<channel>` and
raises health to at least degraded. It reports withheld output, not proof of loss or duplication.

New Codex fresh rehydration has a separate, narrow Startup classification: a current, matching
`shadow`/`fresh` execution context must pass native rollout identity, CLI non-child metadata and
creation-time checks; when a first-prompt digest exists, the first real input must match its raw,
untrimmed text hash. The extractor only selects real input. Incomplete native evidence defers
registration to a later tick. See the [fresh conditions](relay-state-contract.md#appendix-tui-o-unseen-resume-boundary).
This does not automatically resolve old Pending links, including the investigated sequence 122.

The operator boundary-resolution CLI was retired (#7266). Use ordinary `/clear` for a fresh
session. Do not edit the ledger or cursor. A live unresolved source continues to hold output.
Elapsed time, hook time and EOF alone cannot establish a safe delivery start.

On startup and during capture the writer checks the binding history and end evidence. A
confirmed switch or an absent producer allows the writer to close the drained prefix. A
verified restart covers only the bytes through its cutoff. Check the original channel for a
notice identifying the time of the first missed reply. The writer waits for the notice to
enter the outbox before recording the exclusion. A reply already delivered through a closed
official range needs no notice. If health remains degraded, check for an active producer,
an open official range, incomplete capture, or an outbox enqueue failure.

See the [TUI O resume contract](relay-state-contract.md#appendix-tui-o-unseen-resume-boundary)
for code evidence, acceptance-test assertions and health reconciliation.
