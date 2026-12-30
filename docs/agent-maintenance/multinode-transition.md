# Multinode Transition

Use this map when changing where a gateway, worker or provider runs. A
cluster-wide side effect needs a single owner or a durable claim. A local
resource must stay on the node that owns it. Check each boundary independently
during failover.

## Surface map

| Feature | Owner and entry point | Invariant |
| --- | --- | --- |
| Discord gateway | `src/services/discord/connect.rs` starts the bot. `src/services/discord/connect/gateway_runtime.rs` runs the gateway, `src/services/discord/connect/gateway_lease.rs` maintains its lease and `src/services/discord/connect/shutdown.rs` handles shutdown. | A gateway that loses the lease must stop accepting work for that provider. |
| Supervised workers | `WORKER_SPECS` in `src/server/worker_registry.rs` selects `LeaderOnly` or `WorkerLocal`. `src/server/worker_registry/registry.rs` starts and supervises workers. `src/server/worker_registry/status.rs` exposes their status. | Follow `supervise_leader_tokio_worker` for leadership loss. Keep local maintenance on each node. |
| Shared maintenance | `policy_tick_loop` in `src/server/maintenance_tick.rs` and `github_sync_loop` in `src/server/github_sync.rs` | Preserve the advisory locks when changing worker startup or re-entry. |
| Worker discovery | `bootstrap` and `spawn_heartbeat_loop` in `src/services/cluster/node_registry.rs` | A worker must be live and advertise the required capabilities before receiving new work. |
| Intake placement | `try_route_intake` and `resolve_target` in `src/services/cluster/intake_router_hook.rs` | Check explicit routing, preferred labels and the existing session owner against the request. |
| Durable admission | `acquire_owner_in_tx`, `transfer_owner_in_tx` and `insert_admission_savepoint` in `src/services/cluster/intake_router_hook/owner_record.rs` | Keep the selected instance and owner generation with the input. Preserve the idempotency key across retries. |
| Channel or thread session | `src/services/chat/session/runtime.rs`, `src/services/chat/input/start/intake_turn.rs` and `src/services/chat/recovery/session_reader.rs` | Verify the recorded execution node, provider, endpoint, pane and nonce before reattachment or destructive cleanup. |
| Interactive execution | `src/services/session_host/hosted_turn_launch.rs` launches Claude or Codex on hc or rex. `src/services/chat/answer/agy/producer.rs` owns recorded agy execution. | Resolve host, workspace and provider availability on the execution node. |
| Local tools and caches | `src/services/mcp_config.rs`, `src/services/memory/memento.rs` and `src/services/observability/mod.rs` | MCP availability, cached sessions and process telemetry are local. Use durable storage for facts needed by other nodes. |

## Routing and recovery

`node_supports_intake_request` in `src/services/cluster/intake_worker_capabilities.rs`
checks the provider and any required protocol. A request with
`preserve_on_cancel=true` requires `preserve_on_cancel_v1`. A live owner
that lacks this capability is incompatible with the request. Expiring its
heartbeat would also change routing for other requests.

The gateway lease, intake owner and delivery lease protect different work.
After a restart, verify the channel or thread owner before starting another
turn. For Claude and Codex output, follow `src/services/tui_o/writer/` and
`src/services/chat/finish/writer_completion.rs`. For recorded agy turns,
follow `src/services/chat/answer/agy/recovery_ports.rs`. A worker recovering
a shared row can only tear down a runtime it owns locally.

## Rolling upgrades

Stage compatible binaries on all nodes before advancing the shared schema.
A binary that lacks an already recorded migration can refuse to start. This
includes the preservation field, owner generations and idempotency index in
migrations [0093](../../migrations/postgres/0093_intake_outbox_preserve_on_cancel.sql),
[0094](../../migrations/postgres/0094_intake_session_owners.sql) and
[0095](../../migrations/postgres/0095_intake_outbox_idempotency_key_index.sql).
A nullable owner stamp can represent earlier input. Check existing rows
before tightening a constraint or changing which statuses a worker accepts.

For a new request protocol, upgrade workers and check the capabilities they
advertise before enabling the producer. If a rollout stops, verify the
database migration state before restarting an earlier binary.

## Two-node checks

Use the [two-node smoke procedure](multinode-two-node-smoke.md). Include a
thread as well as its parent when changing intake routing.

- Stop a worker heartbeat and check that new work avoids the expired node.
- Remove a required capability from a live owner and check that an incompatible
  request cannot silently switch owners.
- Transfer leadership with pending work. Verify a single gateway and a single
  owner for each leader-only side effect.
- Interrupt delivery after a claim. Check that recovery reconciles the same
  input without duplicate delivery.
- Reattach a session on its recorded node and check that another node cannot
  operate the pane or reuse its local MCP session.

## Comparing deployment evidence

`/api/health` exposes `delivery_record_rollout` and `release_source`.
`delivery_record_rollout_health_json` in `src/services/discord/outbound/mod.rs`
reports a fixed compatibility view. Verify actual answer delivery through
the writer's receipts and channel history.

**Reading `release_source`.** `deployed_repo_head` is the 40-hex the deploy script
recorded; `deployed_repo_dirty` is its checkout-cleanliness verdict, passed through
verbatim as `"true"`, `"false"`, or `"unknown"` (the writer could not tell).
`"unknown"` is not a clean checkout. Recognizing `repo_dirty` changes two
observable shapes. A current-writer manifest with a confirmed `repo_dirty` but no
confirmed head or migration moves from `unobserved` to `partial`; an older manifest
with both older facts confirmed but no `repo_dirty` moves from `observed` to
`partial` and reports `repo_dirty_missing`. A non-string `repo_dirty` is now a
recognized-field type error that rejects the whole manifest as
`manifest_invalid_json`. These observation fields do not feed deployment readiness:
the deploy gate reads its existing top-level readiness predicates, including
`fully_recovered`, and never reads `release_source.observation_status`.

**Expected state.** Both nodes return this object from public `/api/health`, report
the same 40-hex `deployed_repo_head` with `deployed_repo_dirty` of `"false"`, and
keep the existing `fully_recovered` and canonical deploy/drain evidence
requirements:

```jsonc
"delivery_record_rollout": {
  "shadow_enabled": false,
  "authority_enabled": true,
  "mode": "authority_only",
  "dedup_authority": "durable_delivery_record_frontier",
  "same_turn_backward_write_enforcement": "enforcing",
  "flag_source": { "shadow": "compiled_default", "authority": "compiled_default" },
  "warning_count": 0,
  "configuration_warnings": []
}
```
