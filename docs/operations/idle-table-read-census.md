# #8468: source census for eight idle-write tables

The input was a 27-second delta of PostgreSQL table scan counters after 47 hours with no recorded inserts or updates. It is not a count of SQL statements, disk reads, empty relations or unnecessary reads. `src/server/routes/health_api/response.rs:299` exposes separate, instrumented `pg_census` statement and pool counters. No production measurement was performed for this patch.

| Path | What the patch removes | What still needs a read |
| --- | --- | --- |
| Campaign live status, agent list and detail, routine tick | All dispatch and automatic queue lookups on these paths, even with historical rows. Dispatch, queue and linked session fields return null, running returns false and agent current task returns null. | Campaigns still resolve issue cards. Agents retain completion counts, token totals and live session information. Routines still check active sessions. |
| Session update/delete replay fence | Lookup for a NULL dispatch or receipt link. | A non-NULL link still consults the actual disposition; withheld replay still fences update and deletion. |
| Repost tick | Per-key expiration, payload and attempt reads for keys that have a durable receipt and no open slot. | Attribution still includes all keys. A receipted key with an open slot is not done. Grants, lease checks, pending work and recovery stay authoritative. |
| Session identity and owner refresh | Alias lookup with no supplied key; one empty active-owner scan per channel in a refresh batch. | Keyed alias lookup, conflicting identity, provider and generation checks remain. Owner batches read the matching active set at the statement snapshot. |
| Remote mailbox | A normal outbox entry, an all-synthetic input batch and Discord events that cannot have been admitted do not need a request-history lookup. | An eligible real input can have remote custody even after a rebind or body pruning, including on another node. The outbox marker only selects a lookup: the ownership lookup by outbox ID still supplies the original destination and verifies the content digest. Configured or draining workers still run. |

**Retirement decision.** No product code inserts rows into `task_dispatches` or `auto_queue_entries`, so these status joins can be removed now. [#7438 r10](https://github.com/itismyfield/AgentDesk/issues/7438) records that the automatic queue is gone. Its confirmation requirement concerns the campaign ledger. Dropping the tables and retiring replay fences require separate review and confirmation.

## Direct SQL locations before the patch

File and line numbers below refer to `d19243f127762083436c96c74888df8ee3436155`. Locations cover direct relation references in runtime Rust SQL (`FROM`, `JOIN`, `UPDATE`, `USING`, including scans from a DELETE or UPDATE that affects no rows). Migration references include one-time DML and previous definitions, not just functions running on each request. Table declarations, inserts, test fixtures and generated FK checks are not service read sites.

### `task_dispatches`

- `src/db/agent_read.rs:15`
- `src/db/campaigns.rs:734,744`
- `src/db/dispatched_sessions/hook_update.rs:91,92`
- `src/db/dispatched_sessions/listing.rs:72`
- `src/services/agents/query.rs:169`
- `src/services/routines/runtime.rs:374`
- `src/services/transcript_view.rs:208,309`
- `migrations/postgres/0010_issue_card_unique_upsert.sql:21`
- `migrations/postgres/0067_task_dispatches_status_check.sql:1`
- `migrations/postgres/0136_request_replay_disposition.sql:81,223,248,299,330`

### `auto_queue_entries`

- `src/db/campaigns.rs:753`
- `migrations/postgres/0010_issue_card_unique_upsert.sql:41`
- `migrations/postgres/0136_request_replay_disposition.sql:251`

### `o_piece_attempts`

- `src/db/o_piece_attempts.rs:215,241,298`
- `src/db/o_piece_delivery.rs:503`

### `o_piece_delivery`

- `src/db/o_piece_attempts.rs:139`
- `src/db/o_piece_delivery.rs:338,353,368,494,529`
- `src/services/tui_o/repost/projection.rs:100,133`

### `session_key_aliases`

- `src/db/dispatched_sessions/canonical_identity.rs:459,535`
- `src/db/dispatched_sessions/hosted_execution.rs:814,835,838`
- `src/db/dispatched_sessions/key_promotion.rs`
- `src/db/dispatched_sessions/provider_resume_fence.rs:138`
- `src/db/dispatched_sessions/thread_gc.rs:33`
- `src/services/discord/session_locator.rs:58`
- `src/services/discord/turn_presence/activity/unbound/live_publication.rs:38`
- `migrations/postgres/0101_canonical_discord_session_identity.sql:41,59,71`

### `intake_outbox`

- `src/bootstrap.rs:108`
- `src/db/dispatched_sessions/hosted_execution/external.rs:184,362`
- `src/db/intake_outbox.rs:255,266`
- `src/db/intake_outbox/pre_accept_sweep.rs:87,155,161,166,257`
- `src/db/intake_outbox/worker_status.rs:86,137,200,228,294,330,407,422`
- `src/db/intake_outbox_delivery_proof.rs:7,9,42,134,137,165,168,185,207,236`
- `src/db/intake_outbox_dispatch_stamp.rs:11`
- `src/db/intake_outbox_force_fail.rs:63,83,93,110`
- `src/db/o_channel_activation.rs:104`
- `src/db/o_channel_activation/owner.rs:26`
- `src/db/replay_disposition.rs:11,44`
- `src/db/replay_disposition/hold_notice.rs` (removed), line 73
- `src/db/replay_disposition/receipt.rs:62`
- `src/db/replay_disposition/write.rs`, lines 98, 122, 257, 270
- `src/db/replay_disposition/write/hold_notice.rs` (removed), lines 24, 97
- `src/db/replay_disposition/write/start.rs:134,214,278`
- `src/services/cluster/intake_router_hook.rs:420`
- `src/services/cluster/intake_router_hook/o_input/fallback_route.rs:332`
- `src/services/cluster/intake_router_hook/owner_record.rs:398,414,427,467`
- `src/services/cluster/intake_router_hook/owner_record/cleanup.rs:67,72,98,166,206,227,236,237,242,250,255,274`
- `src/services/cluster/intake_router_hook/owner_record/custody.rs:70,123,151,160,223,233,245,298,320,373,383,412,434`
- `src/services/cluster/intake_router_hook/owner_record/input_start.rs`, lines 48, 119
- `src/services/cluster/intake_router_hook/owner_record/output.rs:108,119,214,235`
- `src/services/cluster/intake_router_hook/owner_record/plan.rs:98,111,138,152,224,229`
- `src/services/cluster/intake_worker/o_input.rs:50`
- `src/services/discord/commands/control/clear_teardown/execution_cleanup.rs`, line 340
- `src/services/discord/runtime_bootstrap/intake_delivery_sweep.rs:101`
- `src/services/discord/runtime_bootstrap/owner_cleanup.rs:289,348,480,488,516,635`
- `src/services/discord/runtime_bootstrap/owner_execution.rs:306,314`
- `src/services/discord/runtime_bootstrap/queued_recovery_held.rs:160` (removed, #9307)
- `src/services/discord/session_idle_cleanup.rs:512`
- `src/services/tui_o/ownership/execution.rs:211,265`
- `migrations/postgres/0080_intake_outbox_provider.sql:20,29,41,64`
- `migrations/postgres/0126_execution_capacity.sql:15`
- `migrations/postgres/0136_request_replay_disposition.sql:70,89,133,145,256,260,387`
- `migrations/postgres/0137_request_replay_exact_attempt.sql:52,63`
- `migrations/postgres/0164_intake_routing_custody.sql:25,26`
- `migrations/postgres/0166_execution_cleanup.sql:20,21,34,44`

### `intake_session_owners`

- `src/bootstrap.rs:109`
- `src/db/dispatched_sessions/hosted_execution/external.rs:105,183,347`
- `src/db/intake_outbox/pre_accept_sweep.rs:219`
- `src/db/intake_outbox/worker_status.rs:57,97`
- `src/db/o_channel_activation/owner.rs:18`
- `src/server/routes/agents_turn_deliver/card.rs:20`
- `src/services/cluster/intake_router_hook/owner_record.rs:63,94,97,165`
- `src/services/cluster/intake_router_hook/owner_record/adoption.rs:51`
- `src/services/cluster/intake_router_hook/owner_record/cleanup.rs:72,82,98,128,134,140,149,157,201,237,250,274`
- `src/services/cluster/intake_router_hook/owner_record/custody.rs:180,220,266`
- `src/services/cluster/intake_router_hook/owner_record/event.rs:105,145,201,241,251,289,303`
- `src/services/cluster/intake_router_hook/owner_record/input_start.rs`, lines 48, 119
- `src/services/cluster/intake_router_hook/owner_record/output.rs:108`
- `src/services/discord/commands/control/clear_teardown/execution_cleanup.rs`, line 340
- `src/services/discord/commands/session_owner.rs:180`
- `src/services/discord/runtime_bootstrap/owner_cleanup.rs:294,372,431,449,463,595,690,709`
- `src/services/discord/runtime_bootstrap/owner_execution.rs:329`
- `src/services/discord/runtime_bootstrap/queued_recovery_held.rs:166` (removed, #9307; lines 166, 168)
- `src/services/message_outbox.rs:631`
- `src/services/tui_o/ownership/execution.rs:213`

### `remote_agent_requests`

- `src/bootstrap.rs:123`
- `src/services/remote_agent_mailbox.rs:111`
- `src/services/remote_agent_mailbox/store.rs:62,79,84,115,177,204,246,268,290,294,318`

<!-- doc-path-refs: removed src/db/intake_outbox_force_fail.rs -->
