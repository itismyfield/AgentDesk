# AgentDesk Architecture Guide

Contributor guide to the repository. Generate the inventories under `docs/generated/` with `python3 scripts/generate_inventory_docs.py`. Use the commands below to inspect the current `src/` structure.

## Repository Map

- `src/` — runtime code: CLI, HTTP server, Discord bot, orchestration, policy engine, persistence.
- `policies/` — JavaScript lifecycle hooks loaded by `src/engine`.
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

### Discord Runtime

| Path | Purpose |
| --- | --- |
| `src/services/discord/mod.rs` | Shared bot state, boot wiring, cross-module exports. |
| `src/services/discord/router/` | Message intake, thread binding, dispatch guard, control intent parsing. |
| `src/services/discord/turn_bridge/` | Turn execution lifecycle, completion guard, retry handling, memory capture. |
| `src/services/discord/session_runtime.rs` | Session bootstrap, path/worktree resolution, per-channel session state. |
| `src/services/discord/tmux.rs` / `tmux_reaper.rs` | tmux watcher lifecycle, stale session cleanup, reaping. |
| `src/services/discord/recovery_engine.rs` | Restart-time inflight turn recovery. |
| `src/services/discord/placeholder_controller/queued_card_gate.rs` | #5035: sole enforcement point for destroying a channel's queued `📬` card. Evaluates contract G (G1 ∧ G2) under the channel persist lock over the whole mailbox queue and hands out a `QueuedCardTeardown` token no other module can construct. |
| `src/services/discord/gateway.rs` / `discord_io.rs` / `queue_io.rs` | Discord gateway bridge and outbound/inbound message plumbing. |
| `src/services/discord/commands/` | Slash command handlers for session, config, diagnostics, models, receipts, skills. |
| `src/services/discord/agentdesk_config.rs` | YAML/DB/legacy config source-of-truth handling. |
| `src/services/discord/prompt_builder/` / `shared_memory.rs` | Turn prompt assembly and org/shared memory context. |

### Provider and Execution Services

| Path | Purpose |
| --- | --- |
| `src/services/claude.rs`, `codex.rs`, `src/services/stream_json_cli/dialects/agy.rs` | Provider-specific session execution and stream handling. |
| `src/services/provider.rs` / `provider_exec.rs` | Provider abstraction, dispatch, runtime metadata. |
| `src/services/session_backend.rs` | Child-process session backend for non-tmux execution paths. |
| `src/services/tmux_wrapper.rs`, `codex_tmux_wrapper.rs` | Provider wrappers used inside tmux-managed sessions. |
| `src/services/process.rs` / `platform/` | Process-tree control, shell helpers, binary resolution, tmux/platform utilities. |
| `src/services/queue.rs` / `turn_orchestrator.rs` / `turn_lifecycle.rs` | Per-channel queueing, cancellation, active turn bookkeeping. |

### Server and API

| Path | Purpose |
| --- | --- |
| `src/server/mod.rs` | Axum boot, router assembly, background/tick startup. |
| `src/server/routes/mod.rs` | API route registration under `/api`. |
| `src/server/routes/dispatches/` | Dispatch CRUD, Discord delivery, outbox, thread reuse. |
| `src/server/routes/review_verdict/` | Review verdict and decision routes plus review-state storage helpers. |
| `src/server/ws.rs` | Top-level WebSocket endpoint and broadcast plumbing. |
| `src/server/worker_registry.rs` | Supervised worker specs; mirrored to `docs/generated/worker-inventory.md`. |

## Generated Inventories

- `docs/generated/module-inventory.md` is the fastest way to answer “which module owns this code?” It is untracked; generate it locally first (see `docs/generated/README.md`).
- `docs/generated/route-inventory.md` is the authoritative endpoint-to-handler map. Prefer it over manually maintained tables.
- `docs/generated/worker-inventory.md` shows every supervised worker, its start stage, restart policy, and owner.
- After generating the local inventories, run `python3 scripts/generate_inventory_docs.py --check` to compare them with the current source and validate top-level module coverage.

## Troubleshooting: Where to Look

### Discord turn did not start

1. `src/services/discord/router/message_handler.rs` — intake, session/worktree selection, dispatch context hints.
2. `src/services/discord/turn_bridge/mod.rs` — turn spawn, stream loop, completion path.
3. Provider file: `src/services/claude.rs`, `codex.rs`, or `src/services/stream_json_cli/dialects/agy.rs`.

### Session died or output stopped

1. `src/services/discord/tmux.rs` — watcher, session kill, resume, orphan handling.
2. `src/services/discord/turn_bridge/tmux_runtime.rs` — active token and watcher handoff helpers.
3. `src/services/tmux_diagnostics.rs` / `src/services/process.rs` — exit diagnostics and process-tree cleanup.
4. `src/services/discord/recovery_engine.rs` — restart-time restoration.

### Worktree or cwd is wrong

1. `src/services/discord/session_runtime.rs` — session path/worktree creation.
2. `src/dispatch/mod.rs` — card-scoped worktree resolution and dispatch context injection.
3. `src/cli/client.rs` — completion payload fallback for `completed_worktree_path`.

### Kanban or review state is wrong

1. `src/kanban/` — high-level card orchestration (`transition_core.rs`, `transition_cleanup.rs`, `hooks.rs`).
2. `src/engine/transition.rs` — canonical state transitions.
3. `src/engine/ops/kanban_ops.rs` — review-state sync bridge and SQL-side helpers.
4. `src/server/routes/review_verdict/` — review verdict/decision HTTP surface.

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

## Policy and Runtime Flow

- Policy definitions live in `policies/*.js`.
- Hook contracts live in `src/engine/hooks.rs`.
- Policy loading and execution live in `src/engine/loader.rs` and `src/engine/mod.rs`.
- Rust bridge functions live in `src/engine/ops.rs` plus `src/engine/ops/*.rs`.
- Tick orchestration lives in `src/server/policy_tick.rs` (`policy_tick_loop`) and the supervised workers in `src/server/worker_registry.rs`.

## Session Execution Paths

### tmux-backed providers

1. Message intake: `src/services/discord/router/message_handler.rs`
2. Turn spawn: `src/services/discord/turn_bridge/mod.rs`
3. Provider execution: provider module + `*_tmux_wrapper.rs`
4. Watch/recovery: `src/services/discord/tmux.rs` and `src/services/discord/recovery_engine.rs`

### Child-process backend

1. Message intake: `src/services/discord/router/message_handler.rs`
2. Session spawn: `src/services/session_backend.rs`
3. Cleanup: `src/services/process.rs`

### Verified Codex fresh placement (B1b)

N4 stamp 뒤 N3 잔여는 배달하지 않는다. 같은 actor는 Hold와 경보로, 재시작은 경보와 함께 진행으로 끝난다. 원본은 보존된다.

Fresh placement and source consumption use separate gates. A proven fresh root may suspend denied historical cursors; their bytes and cursor metadata remain intact. Tool card rows and eligible unfinished summaries hold in-place rescope, while a cross-nonce bootstrap emits a preservation warning and continues without replaying denied sources.

### Session runtime state (issue #892)

Tmux-backed sessions keep four kinds of runtime state alongside each pane:
the provider jsonl stream (`.jsonl`), the input FIFO (`.input`), the launch
script (`.sh`), and an owner marker (`.owner`). These files live in a
**persistent** per-runtime directory rather than `/tmp/` so that a dcserver
restart does not render a still-alive tmux pane "unusable":

- **Persistent path:** `runtime_root()/runtime/sessions/` (mode `0o700`),
  resolved via `session_host::session_temp_path(session_name, ext)`. The
  directory is created at dcserver startup in `src/cli/dcserver.rs` and
  lazily re-created inside `agentdesk_temp_dir()` for early callers.
- **Legacy `/tmp/` fallback:** wrappers spawned before this migration
  still hold open fds on `/tmp/agentdesk-*` files. Readers go through
  `session_host::resolve_session_temp_path` which prefers the new path
  and falls back to the legacy `/tmp` location so `session_usable`
  checks (`claude::execute_streaming_local_tmux`,
  `codex::execute_streaming_local_tmux`,
  `qwen::execute_streaming_local_tmux`) keep re-attaching to live panes.
  Legacy files are **never** swept at startup — pre-migration wrappers
  may still be writing into them.
- **Size cap policy:** 20 MB rolling head-truncate, **only on the relay jsonl
  AgentDesk owns**. The watcher loop
  (`tmux_watcher/loop_poll_prologue.rs`) periodically — every
  `ROTATION_CHECK_EVERY` = 120 loop ticks, ~30s at the 250 ms base cadence —
  reaches `jsonl_rotation::rotate_owned_jsonl`, which calls
  `truncate_jsonl_head_safe(path, 20 MB, 15 MB)` to keep only the last ~15 MB
  worth of complete lines; a partial leading line is dropped so stream-json
  parsers never observe half-records. That rotation is gated on
  `tmux_common::classify_watcher_jsonl_owner` and rewrites only an `Owned`
  verdict's own resolved path — this session's `session_temp_path` /
  `legacy_tmp_session_path` jsonl. A TUI-direct watcher points at the provider's
  rollout transcript under the Claude/Codex home instead; that, and every other
  file AgentDesk does not own (operator override paths included), is refused,
  reported as "nothing rewritten", and left byte-for-byte (#5452).
- **Cleanup triggers:**
  - Recreate path inside each provider module calls
    `cleanup_session_temp_files(session_name)` before building a fresh
    session; it hits both persistent and legacy locations.
  - `turn_lifecycle::stop_turn_with_policy` calls
    `cleanup_session_temp_files` after a successful forced kill
    (force_kill_turn, `/clear`, etc).
  - `discord::tmux_reaper::reap_orphan_tmux_files` uses the same helper.
  - Startup orphan sweep: `discord::tmux::sweep_orphan_session_files`
    removes files in the persistent sessions dir whose stem has no
    matching live tmux session and whose oldest mtime is older than
    10 minutes. Deliberately skips `/tmp/` to avoid stomping on
    pre-migration wrappers.
- **Key helpers:** `src/services/tmux_common.rs`
  (`session_temp_path`, `legacy_tmp_session_path`,
  `resolve_session_temp_path`, `cleanup_session_temp_files`,
  `truncate_jsonl_head_safe`, `ensure_sessions_dir_on_startup`,
  `persistent_sessions_dir`).

## Data Model Anchors

- `migrations/postgres/` is the authoritative schema; `src/db/postgres.rs` (`POSTGRES_MIGRATOR`) applies it.
- Most operational state hangs off `agents`, `kanban_cards`, `task_dispatches`, `sessions`, `auto_queue_runs`, `auto_queue_entries`, `github_repos`, and `kv_meta`.
- If a doc or handler disagrees with the schema, trust `migrations/postgres/` and update the doc.
