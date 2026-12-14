# AgentDesk

AgentDesk runs teams of AI agents in Discord and gives operators a dashboard for their sessions, routines, campaigns, and connected machines. The Rust server coordinates provider CLIs such as Claude Code, Codex, and Antigravity. Work runs on the node that owns the session, using that node's provider login, workspace, and tools.

## Quick Start

### One-Click Install (macOS)

```bash
curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash
```

This macOS-only installer uses the matching archive from the latest stable [GitHub release](https://github.com/itismyfield/AgentDesk/releases) and verifies it against that release's `checksums.txt` before extracting it. If there is no stable release or it has no matching archive, the installer builds from source. Intel Macs build from source because the release matrix has no Intel Mac archive. For a source build, install Git, the Rust toolchain (Cargo), Xcode Command Line Tools, and the Node.js version in `.nvmrc` with npm. The installer also requires Python 3, curl, and tar.

A release lookup or download error, a missing or invalid checksum, or a checksum mismatch stops installation instead of switching to a source build.

This will:
1. Download and verify the matching release archive or build from source
2. Install the binary, dashboard assets, and bundled runtime files under `~/.adk/release/`
3. Create `~/.adk/release/config/agentdesk.yaml` on a fresh install without replacing existing config
4. Register and start the per-user launchd service
5. Wait for the server, then open the local dashboard for onboarding

Set `AGENTDESK_INSTALL_REPO` or `AGENTDESK_INSTALL_DIR` before running the installer when you need to test a fork or install into a sandboxed runtime root. Non-default install roots get an isolated launchd label and a derived non-8791 loopback port automatically; set `AGENTDESK_LAUNCHD_LABEL` or `AGENTDESK_INSTALL_PORT` only when you need explicit values. The default install root uses the `com.agentdesk.release` service label.

For a portable operator scaffold before wiring real Discord or connector secrets, run:

```bash
python3 scripts/operator-init-portable.py --root ~/.adk/release
```

The helper writes `config/agentdesk.yaml`, prompt stubs, workspace directories, and `config/launchd.env.example` without embedding machine-specific `/Users/<name>` paths in repository templates. Use `--with-obsidian-stubs` only when you want local placeholder directories for the optional Obsidian connector.

### Windows and Linux Native Runtime

Windows and Linux run natively today, but they use the manual/runtime-first path instead of the macOS `curl | bash` bootstrap.

The release workflow targets these archives; a target is not a promise that a binary has been published. Check [GitHub Releases](https://github.com/itismyfield/AgentDesk/releases) for availability:

| Platform | Release archive |
| --- | --- |
| macOS (Apple Silicon) | `agentdesk-darwin-aarch64.tar.gz` |
| Windows (x86_64) | `agentdesk-windows-x86_64.zip` |
| Linux (x86_64) | `agentdesk-linux-x86_64.tar.gz` |

If the matching archive is not available, follow **Build from Source** below. For a manual binary install, download `checksums.txt` from the same release and save it next to your archive.

Linux:

```bash
archive=agentdesk-linux-x86_64.tar.gz
if ! checksum=$(awk -v archive="$archive" '$2 == archive { row = $0; count++ } END { if (count != 1) exit 1; print row }' checksums.txt) ||
   ! printf '%s\n' "$checksum" | sha256sum --strict --check -; then
  echo "Archive checksum verification failed" >&2
  exit 1
fi
```

Windows (PowerShell):

```powershell
$archive = 'agentdesk-windows-x86_64.zip'
$name = [regex]::Escape($archive)
$rows = @(Get-Content -LiteralPath 'checksums.txt' -ErrorAction Stop | Where-Object { $_ -cmatch "\s+${name}$" })
if ($rows.Count -ne 1 -or $rows[0] -cnotmatch "^[0-9a-fA-F]{64}  ${name}$") {
    throw "Missing, duplicate, or invalid checksum for $archive"
}
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256 -ErrorAction Stop).Hash -ine $rows[0].Substring(0, 64)) {
    throw "Archive checksum verification failed"
}
```

1. Extract only the verified archive. Keep its `dashboard/dist` and bundled runtime files together; use the extracted directory as `AGENTDESK_ROOT_DIR`, or install its contents under your chosen runtime root. Stop without extracting if verification fails.
2. Run `agentdesk init` using the extracted binary (`agentdesk.exe init` on Windows). The default root is `~/.adk/release` or `%USERPROFILE%\.adk\release` unless `AGENTDESK_ROOT_DIR` is set.
3. Start one `agentdesk dcserver` in the foreground, or use the service instructions printed by `init` for systemd on Linux or NSSM / `sc.exe` on Windows.
4. Verify the host runtime with `agentdesk doctor`. Mutating repairs require explicit flags such as `agentdesk doctor --fix --allow-restart` or `agentdesk doctor --fix --repair-sqlite-cache`.

### Build from Source

Use Git and the Rust toolchain pinned in `rust-toolchain.toml`. Build the dashboard with npm and the Node.js version in `.nvmrc`.

```bash
git clone https://github.com/itismyfield/AgentDesk.git
cd AgentDesk
cargo build --release --bin agentdesk

./scripts/verify-dashboard.sh

./target/release/agentdesk init
```

On Windows: run the same Git and Cargo commands, use `bash ./scripts/verify-dashboard.sh` from Git Bash, then run `.\target\release\agentdesk.exe init` in PowerShell.

For development build caching, see [the sccache setup guide](docs/ci/sccache-setup.md).

## Onboarding

Open the local dashboard at `http://127.0.0.1:8791` after the Full server starts, or follow `agentdesk init` in a terminal. The port can be changed at installation.

1. **Connect Discord.** Create and invite bots through the Discord Developer Portal; enable Message Content for bots that read channel prompts. Configure the Discord owner and the channels each bot may handle. Keep tokens in the local configuration or the onboarding wizard, never in this repository.
2. **Prepare providers.** Install and sign in to the provider CLI on each execution node. Bind an agent to its Discord channel and workspace; the same agent can have distinct Claude and Codex channel bindings.
3. **Set up PostgreSQL.** Configure `database` for the durable control plane. Routines, campaigns, and multi-machine coordination depend on PostgreSQL. If using `init`, it can write a PostgreSQL Compose template.
4. **Configure session hosting.** For managed Claude/Codex TUI sessions on a supported Unix host, follow the [Herdr operator runbook](docs/agent-maintenance/herdr-runbook.md). Declare verified endpoints in `session_hosts.herdr` and enable the applicable provider's Herdr turn switch. Use the host settings rather than assuming the installer installs Herdr.

Run provider CLIs in dedicated workspaces. The managed Claude TUI path launches Claude with `--dangerously-skip-permissions`; use a task directory, not a broad home or credentials directory. Keep the dashboard bound to loopback by default; for access from another machine, use the [authenticated remote dashboard guide](docs/operations/remote-dashboard-auth.md).

## Features

| Area | What it does |
| --- | --- |
| Discord turns | Route channel or thread messages to the bound agent. Use per-provider bots for conversations, an authorized announce bot for agent handoffs, and a separate notify identity for notices when configured. |
| Herdr session hosting | Run managed Claude and Codex interactive sessions on configured Herdr endpoints. Reattach only when host and session identity can be verified. tmux remains available on supported legacy paths; headless processes are separate and do not promise live pane reattachment. |
| TUI output (`tui_o`) | Follow provider transcript sources for selected sessions and use durable delivery evidence to relay answers and tool activity to Discord. Writer selection, turn policy, and tool cards are configured under `tui_o`. |
| Routines | Schedule or manually trigger recurring work; view run history and results, pause or resume a routine, and store checkpoints in PostgreSQL. |
| Campaigns | Track dependent work as a versioned DAG: phases, blockers, work links, and evidence. Saved campaign status is not proof that a live process is still running. |
| Multiple machines | Run Full and Execution only nodes with shared PostgreSQL. The hub coordinates, runners execute, and the operator can prefer a device for an agent's next session without moving the current one. |
| Dashboard | Review current work, agents and sessions, campaigns, routines, prompt audits, usage statistics, release notes, and settings including node connections. |

See [FEATURES.md](FEATURES.md) for the runtime boundaries and [the generated route inventory](docs/generated/route-inventory.md) for supported endpoints.

## Configuration

Start with [`agentdesk.example.yaml`](agentdesk.example.yaml) as a reference. The default loaded file is `~/.adk/release/config/agentdesk.yaml`; `AGENTDESK_CONFIG` can select a different file. Fill in only the sections your node uses. The example leaves service credentials out; set them through onboarding or in the protected local configuration.

- `decision_gate` controls the decision API policy and deadline.
- `session_hosts` selects hosts for channel bindings. The Herdr runbook covers host preparation and the Claude/Codex switches.
- `tui_o` configures transcript output selection and tool cards. `agy_acp.enabled` is an opt-in, boot-time Antigravity route for human-authored turns; it is off in the example.
- `routines` selects routine directories and execution settings. Enable it after configuring PostgreSQL.
- `cluster` is off by default. Nodes share the same database and use distinct, stable `instance_id` values. New installations can configure a Full hub and Execution only runners. See [node terminology](docs/operations/node-terminology.md), [runner setup](docs/operations/worker-runtime-profile.md), and [preferred execution devices](docs/operations/agent-execution-node.md).

For example, a hub can use:

```yaml
cluster:
  enabled: true
  instance_id: example-main-node
  role: hub
  runtime_profile: full
```

Older examples used `default_preferred_labels: [example-worker]`; that setting is now parsed only. Set an agent's **Preferred execution device** for new sessions. Use the operator-owned `cluster.nodes` entries for trusted remote origins; a runner's self-advertisement does not establish trust.

See [configuration reload classes](docs/config-reload-classes.md) for which fields apply immediately, need a restart, or are seeded at boot. The [settings precedence ADR](docs/adr-settings-precedence.md) and [source-of-truth map](docs/source-of-truth.md) cover runtime overrides and where to edit prompts, skills, and connector settings. The example's empty `kanban` map reflects the historical configuration name still accepted for the relay alert threshold. It does not enable work-card management.

### Runtime Configuration

Runtime overrides and general dashboard settings have separate owners. An explicit runtime override can survive a restart; a boot-seeded setting is read from the hub's seed in clustered deployments. Use `config_hot_reload` to control validated YAML snapshot updates; provider bindings and other boot-only configuration still require a restart.

<!-- BEGIN GENERATED: runtime setting precedence -->
<!-- Generated from the key table in src/services/settings/resolve; regenerate: ADK_WRITE_SETTINGS_PRECEDENCE_DOC=1 cargo test --lib services::settings::resolve:: -->

Rust readers resolve these keys with `settings::resolve`: the persisted value when it outranks YAML, else the node's YAML snapshot, else the default. An unreadable kv layer falls through to YAML and the default.

| Persisted value | YAML field | Default | Persisted value outranks YAML when |
|---|---|---|---|
| `runtime-config` field `dispatchRateLimitGateEnabled` | `runtime.dispatch_rate_limit_gate_enabled` | `true` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `dispatchRateLimitGateDangerPct` | `runtime.dispatch_rate_limit_gate_danger_pct` | `100` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `rateLimitStaleSec` | `runtime.rate_limit_stale_sec` | `600` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `kv_meta` row `context_compact_percent` | `runtime.context_compact_percent` | `60` | it parses as a non-negative integer |
| `kv_meta` row `context_compact_percent_codex` | `runtime.context_compact_percent_codex` | `100` | it parses as a non-negative integer |
| `kv_meta` row `context_compact_percent_claude` | `runtime.context_compact_percent_claude` | the `context_compact_percent` value | it parses as a non-negative integer |
| `kv_meta` row `context_compact_lower_bound_tokens` | `runtime.context_compact_lower_bound_tokens` | `300000` | it parses as a non-negative integer |
<!-- END GENERATED: runtime setting precedence -->

### Environment Variables

The full list of environment variables the binary reads is generated from the
source tree: see [docs/generated/env-reference.md](docs/generated/env-reference.md)
(regenerate with `python3 scripts/generate_env_reference.py`; CI fails when it
drifts). The most commonly used ones:

- `AGENTDESK_ROOT_DIR` — runtime directory (default: `~/.adk/release`)
- `AGENTDESK_CONFIG` — config file path
- `AGENTDESK_API_URL` — base URL the CLI client uses to reach the local API
- `AGENTDESK_TOKEN` — optional Discord bot token forwarded to `dcserver` at startup. **Not** used by `discord-send*` CLI commands and **not** used for `/api/*` auth (that comes from `server.auth_token` in `agentdesk.yaml`)
- `RUST_LOG` — standard tracing filter (default: `agentdesk=info`)

## CLI Reference

Run `agentdesk --help` or check the [generated CLI reference](docs/generated/cli-reference.md) for commands, flags, and platform constraints.

```text
agentdesk status
agentdesk doctor
agentdesk herdr status
agentdesk api GET /api/health
```

## API Overview

Use `/api/docs` on a running Full server or `agentdesk docs` for offline discovery. The [generated route inventory](docs/generated/route-inventory.md) maps routes to their implementation.

| Surface | Starting points |
| --- | --- |
| Agents and sessions | `/api/agents`, `/api/sessions` |
| Campaigns and routines | `/api/campaigns`, `/api/routines` |
| Device registry and session placement | `/api/cluster/nodes`, `/api/cluster/sessions` |
| Discord links and outbound operations | `/api/discord/bindings`, `/api/discord/send`, `/api/discord/send-to-agent` |
| Health and settings | `/api/health`, `/api/health/detail`, `/api/settings` |

The public health summary exposes only safe status. Detailed diagnostics and administrative routes use the configured access controls; see [the API trust boundary](docs/operational-api-trust-boundary.md).

## Architecture

The Full server combines the Discord gateway, turn coordination, HTTP API, and dashboard. The session host owns provider-side process and pane operations, while output readers follow provider transcripts. PostgreSQL supplies shared durable state and leases; provider logins, runtime files, and transcripts remain on the execution node. A runner can execute work without serving the Full dashboard or gateway.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the module map and [the worker inventory](docs/generated/worker-inventory.md) for registered workers.

## Acknowledgments

AgentDesk incorporates and builds upon code from the following projects:

- **[cokacdir](https://github.com/kstost/cokacdir)** (MIT License) — A Rust-based Telegram relay for Claude Code sessions. AgentDesk was originally forked from cokacdir's Telegram relay foundation, then extended with Discord support, session management, tmux lifecycle, and turn bridge functionality.
- **[claw-empire](https://github.com/GreenSheep01201/claw-empire)** (Apache 2.0 License) — Agent avatar sprite images used in the dashboard were sourced from claw-empire.

## License

AgentDesk is licensed under the [MIT License](LICENSE).

You are free to use, modify, and distribute this software, including for commercial purposes. Under the MIT License, redistributions must retain the applicable copyright and permission notices. See [NOTICE](NOTICE) for upstream and other third-party attributions.

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details.
