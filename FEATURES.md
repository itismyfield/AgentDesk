# AgentDesk Feature Specification

AgentDesk coordinates provider sessions and Discord delivery, scheduled routines, and durable campaigns. The [README](README.md) covers installation and onboarding; the [route inventory](docs/generated/route-inventory.md) lists the server's actual endpoints.

## Session Hosts

An agent binding selects a provider, workspace, and Discord channel. The session host boundary handles creation, observation, input, and termination without making the Discord router depend on a particular backend.

- **Herdr:** On Unix, register an endpoint under `session_hosts.herdr.endpoints` and select it by channel or through `default_endpoint`. The Claude and Codex Herdr launch switches, `runtime.herdr_turn_enabled` and `runtime.herdr_codex_turn_enabled`, are opt-in. Changing the host configuration requires a restart.
- **Existing hosting:** An explicit tmux exception is configured with `session_hosts.tmux_channels` where that host is in use. Do not assume a process or terminal can be reattached on every platform. Recovery requires matching execution evidence, not just a session name.
- **Execution nodes:** In a PostgreSQL cluster, device placement decides which registered node starts new work. The selected device needs the matching provider and host. Existing executions stay with their owner. See [node roles](docs/operations/node-terminology.md) and the [session host design](docs/session-host-parity.design.md).

## TUI Output (`tui_o`)

For selected Claude and Codex TUI channels, the O writer reads the bound transcript and posts to Discord. Durable state records the chosen source and delivery progress so restart recovery can distinguish delivered, owed, and uncertain output.

- With no explicit list, `tui_o.writer` selects qualifying TUI bindings by default, subject to boot and ownership checks. An explicit list selects those channels; an already committed store cannot be disabled by simply omitting its channel.
- `tui_o.turn` controls transcript turn mode separately from who posts the body. On a cluster, the O home needs the gateway lease. A selected channel is not necessarily ready: inspect writer health and binding evidence after changing the configuration.
- Do not delete a writer store or repost an uncertain result to get past a hold. Follow [channel selection](docs/tui-o-writer-channels.md) and the [canary and recovery checks](docs/tui-o-writer-canary-runbook.md).

## Routines

Routines attach a script and trigger to recurring work. The server records runs and results in PostgreSQL. The **Routines** dashboard shows schedules, pause state, and run history; operators can also request a run now.

- `routines.enabled` is off by default and requires PostgreSQL when enabled. `routines.dir` holds bundled scripts; `additional_dirs` can supply operator-managed scripts without editing the release copy.
- Routine execution can reuse a session or start a fresh one according to its configuration. The optional headless mode for fresh agent runs is off by default. A paused routine is not eligible for scheduled claims.
- Use `GET /api/routines` for registered routines and `GET /api/routines/{id}/runs` for an individual history. See [routine execution modes](docs/routines/execution-modes.design.md) and [runtime behavior](docs/routines/runtime-reliability.md).

## Campaigns

A campaign is a revisioned PostgreSQL ledger with a stable ID, a dependency graph, and per-node status, evidence, and next action. A campaign survives replacement of the session that wrote it.

- The **Campaigns** dashboard provides campaign and task views. After quota stops, compaction, or restart, load the current campaign before continuing. A saved `running` node is a checkpoint, not proof of a live process.
- Use protected `GET /api/campaigns/{id}` to read the current revision. Updates require the expected revision, so a stale editor cannot overwrite a concurrent change. Revision history is bounded; keep durable checkpoints in the current campaign or link a separate artifact.
- Saving a plan is not the same as observing execution. Use the [campaign API](docs/campaign-ledger.md#api) for the current document and per-node update contracts.

## Operations

The provider bots in configured channels accept turns from authorized users. Informational bots do not need turn authority. See [onboarding](README.md#onboarding) for credentials and invitations.

Use `agentdesk doctor` for host diagnostics, `/api/health` for public readiness, and authenticated `/api/health/detail` for protected detail. Make configuration changes through their owning layer; [settings precedence](docs/adr-settings-precedence.md) and [reload classes](docs/config-reload-classes.md) distinguish live edits from changes that need a restart.

`python3 scripts/generate_inventory_docs.py --check` checks the generated module, route, and worker inventories under `docs/generated/`.
