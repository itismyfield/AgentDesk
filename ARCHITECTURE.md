# AgentDesk Architecture Guide

Contributor guide to the repository. Generate the inventories under `docs/generated/` with `python3 scripts/generate_inventory_docs.py`. Use the commands below to inspect the current `src/` structure.

## Repository Map

- `src/` — runtime code: CLI, HTTP server, Discord bot, orchestration, persistence.
- `dashboard/` — React/Vite UI for the web dashboard.
- `docs/generated/module-inventory.md` — generated Rust module inventory (untracked; build it with the generator above).
- `docs/generated/route-inventory.md` — generated HTTP/WebSocket route inventory.
- `docs/generated/worker-inventory.md` — generated supervised worker inventory.

Install `sccache` with `brew install sccache` for local build caching. AgentDesk build helpers default to `SCCACHE_CACHE_SIZE=15G` and `SCCACHE_IDLE_TIMEOUT=0` while preserving nonempty overrides; see the [sccache setup guide](docs/ci/sccache-setup.md#22-shell-env-release-deploy-and-installer-source-builds) for activation rules, manual-wrapper behavior, and existing-daemon limits.

## Generated `src/` Tree

<!-- BEGIN GENERATED: SRC TREE -->
Run `python3 scripts/generate_inventory_docs.py --src-tree` for the current source tree.
<!-- END GENERATED: SRC TREE -->

## High-Signal Module Map

### Top-Level Rust Modules

When top-level files or directories change, update `TOP_LEVEL_MODULE_PURPOSES` in `scripts/generate_inventory_docs.py`. Inventory checks fail on missing or stale descriptions.

<!-- BEGIN GENERATED: TOP LEVEL MODULE MAP -->
Run `python3 scripts/generate_inventory_docs.py --top-level-map` for the current module map.
<!-- END GENERATED: TOP LEVEL MODULE MAP -->

### Discord and shared chat runtime

| Path | Purpose |
| --- | --- |
| `src/services/discord/connect.rs` | Bot startup and gateway ownership. |
| `src/services/discord/receive.rs` | Discord events, including message and thread intake. |
| `src/services/discord/gateway.rs` and `src/services/discord/outbound/` | Gateway operations and delivery of notifications and edits. |
| `src/services/discord/commands/` and `src/services/chat/actions/` | Slash command adapters and shared actions. |
| `src/services/chat/state.rs` | Shared runtime state. |
| `src/services/chat/input/` and `src/services/chat/queue/input_owner/` | Input admission, ownership and provider handoff. |
| `src/services/chat/session/runtime.rs` | Session bootstrap, workspace and thread worktree selection. |
| `src/services/chat/settings/agentdesk_config.rs` | Bot configuration and settings sources. |
| `src/services/chat/prompt/` | System prompt assembly and shared memory context. |
| `src/services/chat/watch/` and `src/services/chat/recovery/` | Activity observations and restart recovery. |
| `src/services/tui_o/writer/` | Post transcript pieces under a delivery lease and reconcile uncertain results against channel history. |
| `src/services/chat/finish.rs` | Turn settlement and cleanup. |

### Provider and execution services

| Path | Purpose |
| --- | --- |
| `src/services/session_host/hosted_turn_launch.rs` | Launch Claude and Codex on the selected hc or rex host. |
| `src/services/claude/hosted_turn.rs` and `src/services/codex/hosted_turn.rs` | Provider-specific interactive turns and native transcript handling. |
| `src/services/agy_acp/` and `src/services/chat/answer/agy/` | Antigravity ACP sessions, recorded turns and answer delivery. |
| `src/services/provider.rs` and `src/services/provider_exec.rs` | Provider abstraction and bounded calls. |
| `src/services/session_backend.rs` | Child-process session backend. |
| `src/services/process.rs` and `src/services/platform/` | Process-tree control, shell helpers and binary resolution. |
| `src/services/turn_orchestrator.rs` and `src/services/turn_lifecycle.rs` | Per-channel mailbox, cancellation and active turn bookkeeping. |

### Server and API

| Path | Purpose |
| --- | --- |
| `src/server/mod.rs` | Axum boot, router assembly, background/tick startup. |
| `src/server/routes/mod.rs` | API route registration under `/api`. |
| `src/server/ws.rs` | Top-level WebSocket endpoint and broadcast plumbing. |
| `src/server/worker_registry.rs` | Supervised worker specs; mirrored to `docs/generated/worker-inventory.md`. |

## Generated Inventories

- `docs/generated/module-inventory.md` is the fastest way to answer “which module owns this code?” It is untracked; generate it locally first (see `docs/generated/README.md`).
- `docs/generated/route-inventory.md` is the authoritative endpoint-to-handler map. Prefer it over manually maintained tables.
- `docs/generated/worker-inventory.md` shows every supervised worker, its start stage, restart policy, and owner.
- After generating the local inventories, run `python3 scripts/generate_inventory_docs.py --check` to compare them with the current source and validate top-level module coverage.

## Troubleshooting: Where to Look

### Discord turn did not start

1. `src/services/discord/receive.rs` (`handle_event`) accepts the Discord event.
2. `src/services/chat/input/start/intake_turn.rs` (`handle_text_message`) handles the text and prepares the turn.
3. `src/services/chat/input/start/provider_dispatch.rs` dispatches the input. For writer-owned turns, `src/services/chat/input/start/writer_turn.rs` checks submission and waits for token release when requested.

### Session died or output stopped

1. `src/services/chat/recovery/session_reader.rs` — exact execution reattachment and retirement.
2. `src/services/chat/stop/mod.rs` — active turn cancellation and provider interruption.
3. `src/services/chat/session/terminate.rs` — Session termination and durable row retirement.
4. `src/services/process.rs` — nonterminal provider process-tree cleanup.

### Worktree or cwd is wrong

See `src/services/chat/session/runtime.rs` for session path and worktree creation.

### API endpoint is missing or behaving unexpectedly

1. `src/server/routes/mod.rs` — confirm registration.
2. Relevant handler file under `src/server/routes/`.
3. `docs/generated/route-inventory.md` — confirm method/path/handler mapping.
4. `src/server/ws.rs` — for the top-level `/ws` endpoint.

### Startup failed

1. `src/bootstrap.rs` — config/db/runtime assembly.
2. `src/config.rs` — config load/defaults.
3. `src/db/mod.rs` and `src/db/postgres.rs` (`POSTGRES_MIGRATOR`, which embeds `migrations/postgres/`) — DB open/migrations.
4. `src/launch.rs`, `src/server/mod.rs` (`run`) — runtime and HTTP boot.

## Runtime Maintenance

- Tick orchestration lives in `src/server/maintenance_tick.rs` (`policy_tick_loop`) and the supervised workers in `src/server/worker_registry.rs`.

## Session Execution Paths

### Interactive and headless providers

1. Message intake: `src/services/discord/receive.rs`.
2. Interactive turns launch the provider directly on hc or rex. Claude and Codex read native transcripts and send input through the verified host.
3. Antigravity uses its ACP or existing headless path. Explicit headless execution uses the provider process and structured output, not a persistent wrapper or FIFO.

### Verified Codex fresh placement (B1b)

N4 stamp 뒤 N3 잔여는 배달하지 않는다. 같은 actor는 Hold와 경보로, 재시작은 경보와 함께 진행으로 끝난다. 원본은 보존된다.

Fresh placement and source consumption use separate gates. A proven fresh root may suspend denied historical cursors; their bytes and cursor metadata remain intact. Tool card rows and eligible unfinished summaries hold in-place rescope, while a cross-nonce bootstrap emits a preservation warning and continues without replaying denied sources.

### Session runtime state

Interactive hosts retain provider transcripts and session identity data. AgentDesk
keeps the launch and ownership artifacts needed to verify and recover the same
session under `runtime_root()/runtime/sessions/`. Existing path resolution
continues to support retained artifacts; external provider transcripts are not
AgentDesk-owned files.

The Claude/Codex wrapper commands and their FIFO transport are retired (#8705).
Old recordings may still be decoded as historical data, but cannot start or
recover a wrapper turn. Old wrapper foregrounds are not direct-provider
evidence, and old wrapper process types are not eligible for live adoption.

## Data Model Anchors

- `migrations/postgres/` is the authoritative schema; `src/db/postgres.rs` (`POSTGRES_MIGRATOR`) applies it.
- Most operational state hangs off `agents`, `sessions`, `github_repos`, and `kv_meta`.
- If a doc or handler disagrees with the schema, trust `migrations/postgres/` and update the doc.
