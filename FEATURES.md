# AgentDesk features

## Discord and agent sessions

A channel binding identifies the agent, provider, and workspace. A role can have multiple provider-specific bindings, such as a Claude channel and a Codex channel. Threads can inherit their parent's binding. Human messages and authorized handoffs enter the turn intake; notices posted by an informational bot are not new work. See the [Discord command policy](docs/discord-command-policy.md) and [session lifecycle](docs/discord-session-lifecycle.md).

- **Managed terminals:** Use a configured Herdr endpoint for new Claude and Codex TUI channels on Unix. After a server restart, AgentDesk can reattach to a surviving pane only if the endpoint, pane binding and process identity match. See the [Herdr operator runbook](docs/agent-maintenance/herdr-runbook.md).
- **Other execution paths:** The legacy tmux host has been removed. A Claude or Codex channel without a managed terminal refuses its turns; it does not fall back to a headless provider run. Resuming a saved conversation in a new process is not reattaching to the original process.
- **Transcript output (`tui_o`):** The writer follows the recorded provider transcript, publishes response and tool activity to Discord, and records delivery evidence. Output ownership and verified source identity decide what can be recovered; ambiguous evidence is not permission to resend.
- **Antigravity:** Antigravity channels use a resident ACP client with a recorded relay on Unix. `agy_acp.enabled` turns it on and is off by default; without it a channel turn is refused before it starts.

## Routines

Routines schedule recurring work and can be run manually. The runtime persists schedules, run results, and checkpoints in PostgreSQL. Operators can pause and resume routines and inspect run history on the dashboard or through `/api/routines`. Agent-backed routines can use agent sessions, while bundled or operator-supplied routine scripts remain a separate execution surface. See [routine runtime reliability](docs/routines/runtime-reliability.md).

## Campaigns

A campaign is a durable, revisioned graph of work and dependencies. Nodes can track phases, assignments, blockers, acceptance criteria, issue/PR links, and evidence. The dashboard and `/api/campaigns` read and update this ledger with revision checks, so stale edits do not replace a newer plan. The saved node status and the observed state of a running session are separate. See the [campaign ledger](docs/campaign-ledger.md).

## Multiple machines

Full nodes and Execution only runners can share one PostgreSQL control plane. Each device registers its identity and capabilities; leases and claims coordinate ownership. Execution stays node-local, including provider credentials, workspaces, and transcripts. An agent's preferred device applies to new sessions, not to an existing session's ownership. Remote requests still require the configured trust and authentication rules. See [node roles](docs/operations/node-terminology.md) and [runner setup](docs/operations/worker-runtime-profile.md).

## Dashboard and API

| Dashboard page | Purpose |
| --- | --- |
| Home | Current agent activity and work that needs attention |
| Campaigns | Campaign nodes, dependencies, evidence, and progress |
| Agents | Agent configuration, skills, and connected sessions |
| Routines | Schedules, run history, and routine controls |
| Audit and Stats | Prompt audit, memory anchors, and usage statistics |
| Release notes | Recent AgentDesk changes |
| Settings | Server and runtime configuration, connections, and registered devices |

The dashboard is served by the Full runtime. The public health summary is separate from protected detailed diagnostics and write APIs. `/api/docs` and [the generated route inventory](docs/generated/route-inventory.md) describe the current endpoints. The [CLI reference](docs/generated/cli-reference.md) lists local operator commands.

## Configuration and deployment

Use [the README](README.md) for installation, [the YAML example](agentdesk.example.yaml) for current top-level configuration sections, and [reload classes](docs/config-reload-classes.md) for restart requirements. The Python config-example gate compares the template's active top-level keys with the Rust configuration's deserializable keys, so adding a new section also requires documenting it in the example.
