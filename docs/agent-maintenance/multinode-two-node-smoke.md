# Multinode Two-Node Smoke

Last refreshed: 2026-12-22.

This smoke is the physical MacBook + Mac mini runtime check.

## Physical Smoke

Run this only against a release runtime against the shared PostgreSQL instance.
Do not stop `AgentDesk-*` tmux work sessions unless the operator explicitly asks.

1. Start Mac mini as the configured leader:

```bash
AGENTDESK_CLUSTER_ENABLED=true \
AGENTDESK_CLUSTER_INSTANCE_ID=mac-mini-release \
AGENTDESK_CLUSTER_ROLE=leader \
scripts/deploy-release.sh
```

2. Start MacBook as worker:

```bash
AGENTDESK_CLUSTER_ENABLED=true \
AGENTDESK_CLUSTER_INSTANCE_ID=mac-book-release \
AGENTDESK_CLUSTER_ROLE=worker \
scripts/deploy-release.sh
```

3. Verify node registry and role split:

```bash
curl http://localhost:8787/api/cluster/nodes
```

Expected:

- two distinct `worker_nodes` rows
- exactly one `effective_role=leader`
- exactly one configured `cluster.role=leader`; all-`auto` clusters can elect a
  runtime leader but skip destructive config-to-DB agent roster sync, so
  `agentdesk.yaml` roster edits can remain frozen
- MacBook/Mac mini capability surfaces differ where expected

## Evidence To Record

When the physical smoke runs, record in the tracking issue or PR:

- timestamp and hosts
- `/api/cluster/nodes` summary
- any skipped steps and why
