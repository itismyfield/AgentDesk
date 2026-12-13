# AgentDesk

> Host AI agent sessions, deliver their output to Discord, and manage recurring work and multi-step campaigns from a web dashboard.

AgentDesk is a Rust control plane for supported provider CLIs such as Claude Code and Codex. It binds Discord channels to provider sessions and can coordinate multiple execution nodes through a shared PostgreSQL database.

## Quick Start

### One-Click Install (macOS)

```bash
curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash
```

This macOS-only installer uses the matching archive from the latest stable release and verifies it against that release's `checksums.txt` before extracting it. If there is no stable release or it has no matching archive, the installer builds from source. Intel Macs build from source because the release matrix has no Intel Mac archive. For a source build, install Git, the Rust toolchain (Cargo), Xcode Command Line Tools, and the Node.js version in `.nvmrc` with npm. The installer also requires Python 3, curl, and tar.

A release lookup or download error, a missing or invalid checksum, or a checksum mismatch stops installation instead of switching to a source build.

This will:
1. Download and verify the matching release archive or build from source
2. Install to `~/.adk/release/`
3. Create `~/.adk/release/config/agentdesk.yaml`
4. Register a launchd service (auto-starts on boot)
5. Open the web dashboard for guided onboarding

Set `AGENTDESK_INSTALL_REPO` or `AGENTDESK_INSTALL_DIR` before running the installer when you need to test a fork or install into a sandboxed runtime root. Non-default install roots get an isolated launchd label and a derived non-8791 loopback port automatically; set `AGENTDESK_LAUNCHD_LABEL` or `AGENTDESK_INSTALL_PORT` only when you need explicit values. The default install root keeps the existing `com.agentdesk.release` label path so the bootstrap remains compatible with the current published release binary.

For a portable operator scaffold before wiring real Discord or connector secrets, run:

```bash
python3 scripts/operator-init-portable.py --root ~/.adk/release
```

The helper writes `config/agentdesk.yaml`, prompt stubs, workspace directories, and `config/launchd.env.example` without embedding machine-specific `/Users/<name>` paths in repository templates. Use `--with-obsidian-stubs` only when you want local placeholder directories for the optional Obsidian connector.

### Windows and Linux Native Runtime

Windows and Linux run natively today, but they use the manual/runtime-first path instead of the macOS `curl | bash` bootstrap.

The release workflow targets these archives. Download one only if it is available on the public release page:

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

1. Extract only the verified archive and put the binary on your PATH. If verification fails, stop without extracting or installing it.
2. Run `agentdesk init` (`agentdesk.exe init` on Windows) to create the runtime under `~/.adk/release` or `%USERPROFILE%\.adk\release`.
3. Start `agentdesk dcserver` directly, or register the generated service path with `systemd --user` on Linux or `nssm` / `sc.exe` on Windows.
4. Verify the host runtime with `agentdesk doctor`. Mutating repairs require explicit flags such as `agentdesk doctor --fix --allow-restart` or `agentdesk doctor --fix --repair-sqlite-cache`.

The server and dashboard do not require a terminal multiplexer. Interactive provider sessions still need a supported host on the execution node. Install and authenticate the provider CLI there; installing the AgentDesk server does not provision provider accounts or make a Unix session host available on Windows.

### Build from Source

Use Git and the Rust toolchain (Cargo) on your platform. Build the dashboard with the Node.js version in `.nvmrc` and npm.

```bash
git clone https://github.com/itismyfield/AgentDesk.git
cd AgentDesk
cargo build --release --bin agentdesk

# Verify the dashboard with the same command CI uses (Node >=22)
./scripts/verify-dashboard.sh

# Initialize
./target/release/agentdesk init
```

On Windows: run the same Git and Cargo commands, use `bash ./scripts/verify-dashboard.sh` from Git Bash, then run `.\target\release\agentdesk.exe init` in PowerShell.

#### Shared rustc Cache with `sccache`

AgentDesk intentionally keeps a separate `target/` directory per worktree. Sharing `CARGO_TARGET_DIR` across always-parallel worktrees causes Cargo lock contention, so the supported acceleration path is a shared `sccache` rustc cache instead.

- `.cargo/config.toml` no longer hard-codes `rustc-wrapper`, so bare `cargo build` / `cargo test` / `cargo check` works on every machine regardless of whether `sccache` is installed. No more `RUSTC_WRAPPER=` workaround for agents or subagents.
- for bare Cargo commands, opt in manually with `export RUSTC_WRAPPER=sccache` after installing `sccache`. This uses inherited settings or sccache's own defaults; it does not apply AgentDesk's cache size or idle settings.
- release/deploy scripts and the installer's source-build path call `setup_sccache_env` from `scripts/_defaults.sh` to activate caching when sccache is installed.
- Linux/Windows CI configures sccache through workflow environment settings and the Mozilla action. macOS CI runs only on GitHub-hosted runners and disables sccache.
- the shell helper and POSIX campaign wrapper (`scripts/build_token.py`) default to `SCCACHE_CACHE_SIZE=15G` and `SCCACHE_IDLE_TIMEOUT=0` (no idle exit). Unset or empty values use these defaults; nonempty overrides remain intact. The campaign wrapper skips activation entirely when `RUSTC_WRAPPER` or `CARGO_BUILD_RUSTC_WRAPPER` is already present, even empty, so a manually configured wrapper does not receive these defaults.

The 15G limit bounds the shared cache on hosts that also carry several lane build targets; it does not preallocate that space. New environment settings do not reconfigure an already running daemon. See the [sccache setup guide](docs/ci/sccache-setup.md) for activation and daemon-restart boundaries.

Install `sccache` to actually engage caching:

```bash
brew install sccache
# or, if a package manager is unavailable:
cargo install sccache --locked
export RUSTC_WRAPPER=sccache   # add to shell rc for persistence
```

```powershell
winget install Mozilla.sccache
$env:RUSTC_WRAPPER = "sccache"   # add to PowerShell profile for persistence
```

Quick verification / troubleshooting:

```bash
sccache --stop-server || true
sccache --zero-stats || true
RUSTC_WRAPPER=sccache cargo build --bin agentdesk
sccache --show-stats
```

The historical `No such file or directory (os error 2)` failure mode no longer applies because `.cargo/config.toml` does not force the wrapper.

### Dawn LaunchDaemon Operations (macOS)

If you also install observability skills such as `memory-dream`, `service-monitoring`, `version-watch`, and `hardware-audit`, use `scripts/manage_dawn_launchdaemons.py` to manage their dawn `LaunchDaemon` jobs from a single entrypoint.

The script automatically searches common skill install roots in this order:
- `$AGENTDESK_SKILLS_ROOT`
- `$CODEX_HOME/skills`
- `~/.codex/skills`
- `~/.adk/release/skills`
- `<repo>/skills`

First-time bootstrap:

```bash
sudo /opt/homebrew/bin/python3 ./scripts/manage_dawn_launchdaemons.py bootstrap
```

What that one command does:
- installs the `agentdesk-dawn-manager` sudoers drop-in
- installs or refreshes the selected dawn `LaunchDaemon` plists
- keeps later `status` checks on the non-root path by default

Useful follow-ups:

```bash
python3 ./scripts/manage_dawn_launchdaemons.py preflight
python3 ./scripts/manage_dawn_launchdaemons.py status
python3 ./scripts/manage_dawn_launchdaemons.py install
python3 ./scripts/manage_dawn_launchdaemons.py uninstall
```

If your skills live outside the default roots, pass one or more `--skills-root <path>` flags.

## Onboarding

After installation, the web dashboard opens automatically at `http://127.0.0.1:8791`. The onboarding wizard walks you through:

### Step 1: Discord Bot Setup

Create the provider bots you need in the [Discord Developer Portal](https://discord.com/developers/applications). A configured provider bot receives human turns on its bound channels. A separate `announce` bot can send authorized agent handoffs, and a `notify` bot can post informational notices without triggering turns.

Enable the **MESSAGE CONTENT** Privileged Gateway Intent for bots that read message bodies. The wizard validates the supplied tokens and generates invite links. Grant the permissions required for the channels and threads each bot will use.

### Step 2: Provider Verification
The wizard checks whether Claude Code or Codex CLI is installed and authenticated on your machine. If not, it provides installation and login instructions. Provider setup is **not required** to complete onboarding — you can configure it later.

#### Claude TUI Hosting Security Note
When AgentDesk hosts Claude Code through the Claude TUI session path, it starts the CLI with `--dangerously-skip-permissions` so the Discord relay can drive the interactive TUI without repeated local permission prompts. The working directory is not a sandbox: the CLI runs with the host account's permissions. Use a dedicated worktree or workspace and do not point hosted sessions at home, credential, or operator directories.

Prompt submission also rejects terminal control characters before it writes to the TUI. Newline, carriage return, and tab are allowed for normal prompt text, but escape sequences such as bracketed paste markers (`\x1b[200~` / `\x1b[201~`), DEL, and C1 controls are blocked before the session host can relay them.

### Step 3: Agent Selection
Choose from three built-in role presets or compose a custom team:

| Preset | Agents | Use Case |
|--------|--------|----------|
| **Delivery Squad** | PM, Designer, Developer, QA | Role-based execution team focused on shipping |
| **Operations Cell** | Ops Lead, Scheduler, Support, Records | Stabilizing recurring workflows and incident triage |
| **Insight Desk** | Researcher, Analyst, Strategist, Writer | Research, analysis, and shareable writeups |

Presets ship with Korean-first prompts; English copy is shown side-by-side in the wizard. Custom agents can be added with a name, description, and system prompt — the "AI Generate" button drafts the prompt using your configured provider CLI.

### Step 4: Channel Setup
Map each agent to a Discord channel. The wizard recommends channel names based on agent IDs (e.g., `scheduler-cc` for a Claude-powered scheduler). You can select existing channels or enter new names.

### Step 5: Owner & Confirmation
Enter your Discord User ID (found via Developer Mode → right-click your profile → Copy User ID). The owner gets direct command access and admin privileges. Review the complete setup summary and click "Complete Setup".

## Features

### Session Hosts

Bind each agent's Discord channels to a provider and workspace. On Unix, an operator can route a supported Claude or Codex TUI channel to a configured Herdr endpoint through `session_hosts.herdr`. The host choice takes effect on restart. Host selection and the execution node are distinct: moving where new work starts does not move a running session.

### TUI Output (`tui_o`)

The O writer relays Claude and Codex TUI output from the bound transcript to Discord and keeps durable delivery evidence across restarts. Writer selection and transcript turn mode are separate. See [TUI writer channel selection](docs/tui-o-writer-channels.md) and the [canary runbook](docs/tui-o-writer-canary-runbook.md) before changing either.

### Routines

Schedule recurring work, pause or resume it, and inspect run history in the **Routines** dashboard. Routines require PostgreSQL and are off until `routines.enabled` is set. Bundled and operator-managed scripts can be loaded from separate directories. See [routine runtime settings](docs/routines/runtime-reliability.md).

### Campaigns

Track a goal as a dependency graph of tasks with checkpoints, evidence, and next actions. The **Campaigns** dashboard and protected `/api/campaigns` routes read and update the same PostgreSQL ledger. Read a campaign by its stable ID when resuming work; a saved `running` status is not proof that its previous session is still alive. See the [campaign API contract](docs/campaign-ledger.md#api).

### Multinode Runtime

- **Hub and runners:** Use a stable `cluster.instance_id` per device and inspect the registered nodes with `GET /api/cluster/nodes`. The dashboard distinguishes Hub / Runner roles from Full features / Execution only profiles. See [node terminology](docs/operations/node-terminology.md).
- **Roster ownership:** Configure one `cluster.role: hub` if this installation syncs its YAML agent roster to the database at boot. A runtime election among `auto` nodes does not authorize roster replacement.
- **Execution and coordination:** Choose a preferred device for new work. The node needs authenticated provider CLIs and the capabilities required by the task. PostgreSQL coordinates gateway and work ownership; [resource locks](docs/generated/route-inventory.md) serialize shared resources.

## Configuration

### agentdesk.yaml

The main configuration file is at `~/.adk/release/config/agentdesk.yaml`. Start from [the example](agentdesk.example.yaml), replace the sample IDs and token placeholders, and apply only the sections you need. This excerpt shows bindings and an optional PostgreSQL cluster:

```yaml
server:
  port: 8791              # HTTP server port
  host: "0.0.0.0"         # Bind address
  auth_token: "REPLACE_ME" # Configured API authentication token

discord:
  guild_id: "YOUR_GUILD_ID"
  owner_id: "123456789012345678"
  bots:
    claude:
      token: "YOUR_CLAUDE_BOT_TOKEN"
      provider: claude
      auth:
        allowed_channel_ids: ["123456789012345679"]
        allowed_user_ids: ["123456789012345678"]
    codex:
      token: "YOUR_CODEX_BOT_TOKEN"
      provider: codex
      auth:
        allowed_channel_ids: ["123456789012345680"]
        allowed_user_ids: ["123456789012345678"]

providers:
  claude:
    runtime: tui
  codex:
    runtime: tui

# Optional top-level MCP server registry (used by Memento and other MCP-aware agents)
mcp_servers:
  memento:
    url: http://127.0.0.1:57332/mcp
    auth:
      type: bearer
      token_env_var: MEMENTO_ACCESS_KEY

shared_prompt: ~/.adk/release/config/agents/_shared.prompt.md

agents:
  - id: my-agent
    name: My Agent
    provider: claude                # default provider for this agent
    channels:
      claude:                       # bind one channel per provider you want to use
        id: "123456789012345679"
        name: my-agent-cc
        workspace: ~/.adk/release/workspaces/my-project
        prompt_file: ~/.adk/release/config/agents/my-agent.prompt.md
      codex:
        id: "123456789012345680"
        name: my-agent-cdx
        workspace: ~/.adk/release/workspaces/my-project
    department: engineering
    avatar_emoji: "🔧"

github:
  repos:
    - "owner/repo-name"
  sync_interval_minutes: 10

# PostgreSQL is the live datastore; old SQLite files are retired migration history.
database:
  enabled: true
  host: 127.0.0.1
  port: 5432
  dbname: agentdesk
  user: agentdesk

# Optional multinode runtime identity. Nodes that share the same PostgreSQL
# database coordinate through runner heartbeats, advisory hub leases,
# work ownership, and resource locks.
cluster:
  enabled: true
  instance_id: example-main-node   # use a unique value per host, e.g. example-worker-node
  role: hub                     # Hub; auto | hub | runner; legacy leader/worker values also load
  runtime_profile: full            # Full features; runner selects Execution only
  heartbeat_interval_secs: 10
  lease_ttl_secs: 30
  labels: [example-main, release]
  capabilities:
    providers: [codex, claude, antigravity]
    max_agent_turns: 1
    max_unreal_tests: 0
    mcp:
      unreal_editor:
        healthy: false
  dispatch_routing:
    default_preferred_labels: [example-worker]
  # Operator-owned trust roots for authenticated cross-node session forwarding.
  # Each origin must exactly match that node's advertised cluster.api_base_url.
  # Missing or mismatched entries return a typed 503; advertisements are never
  # accepted as fallback trust configuration.
  nodes:
    example-main-node:
      trusted_forward_origin: "https://main.example.net:8791"
    example-worker-node:
      trusted_forward_origin: "https://worker.tailnet.example:8791"
      # Required only when DNS resolves to RFC1918, IPv6 ULA, or Tailscale CGNAT.
      # Deprecated IPv6 site-local fec0::/10 remains blocked on every transport,
      # even with this opt-in.
      allow_private_forwarding: true
      # HTTPS is the default. If this origin must use cleartext HTTP in a private
      # development network, set this separate flag too and accept bearer exposure
      # on that network. HTTP to public or mixed DNS is always rejected.
      # allow_insecure_http_forwarding: true

# Optional file/MCP memory configuration. Omit the section entirely to use defaults.
memory:
  backend: auto                     # auto | file | memento
  file:
    sak_path: "memories/shared-agent-knowledge/shared_knowledge.md"
    sam_path: "memories/shared-agent-memory"
    ltm_root: "memories/long-term"
    auto_memory_root: "~/.claude/projects/*{workspace}*/memory/"
  mcp:
    endpoint: "http://127.0.0.1:8765"
    access_key_env: "MEMENTO_API_KEY"

```

For canonical edit paths across runtime config, prompts, memory, `CLAUDE.md`, and MCP mirrors, see [`docs/source-of-truth.md`](docs/source-of-truth.md). Legacy config snapshots (`*.pre-*`, `*.bak`, `*.migrated`) are archival only and belong under `~/.adk/release/config/.backups/YYYY-MM-DD/`; use `scripts/archive-config-backups.sh` instead of leaving them beside canonical files.

Authenticated session forwarding uses the configured node origin only after exact advertised-origin, capability, lease freshness, URL, and DNS-address validation. Connections are pinned to the validated DNS answers, preserve hostname-based TLS SNI, ignore environment proxies, and do not follow redirects. HTTPS is required by default. Cleartext HTTP is rejected unless the node enables both `allow_private_forwarding` and the independent `allow_insecure_http_forwarding`; even then every answer must be RFC1918, IPv6 ULA, or Tailscale CGNAT, so public, mixed, loopback, link-local, metadata, multicast, and unspecified targets remain blocked. Deprecated IPv6 site-local (`fec0::/10`) targets are blocked on both HTTP and HTTPS, regardless of either opt-in. The second flag explicitly acknowledges that the shared bearer is visible on the private network and is intended only for constrained development deployments; it is not implied by private-address consent. Roll out without an availability gap in this order: configure `cluster.nodes.<instance>.trusted_forward_origin` on every node (and private-address/cleartext opt-ins only where strictly required), then upgrade runners until they advertise matching origins and forwarding capabilities, and upgrade the gateway/hub last. Existing configurations remain loadable because both opt-ins default to false; a pre-existing HTTP origin starts returning a typed 503 until it is migrated to HTTPS or explicitly restricted to private HTTP with both flags. During the mixed-version interval, a missing trust entry intentionally returns a typed 503 instead of falling back to discovery.

### Runtime Configuration

AgentDesk keeps settings in multiple surfaces on purpose. The contract is per-surface canonical owner plus explicit precedence and restart semantics, not a single physical store. The full decision record lives in [`docs/adr-settings-precedence.md`](docs/adr-settings-precedence.md).

| Surface | Canonical owner | Storage / precedence | Persistence and restart semantics | API |
|---------|------------------|----------------------|-----------------------------------|-----|
| Company settings | General settings UI / callers that own the merged JSON | `kv_meta['settings']` only. No YAML baseline. | Persists until replaced. `PUT /api/settings` is full replace, so callers must merge hidden keys before saving. Retired legacy keys are stripped server-side. | `GET/PUT /api/settings` |
| Runtime config | Dashboard live-runtime controls | Hardcoded defaults < `agentdesk.yaml` `runtime:` < `kv_meta['runtime-config']` override JSON | Applies immediately. Explicit overrides (`__runtimeConfigExplicitKeys`) survive restart ahead of YAML; non-explicit saved values rebase onto YAML/defaults. `runtime.reset_overrides_on_restart=true` resets the whole surface to baseline. | `GET/PUT /api/settings/runtime-config` |
| Config keys | Dashboard context and relay controls | Hardcoded defaults < YAML sections (`runtime:`, `kanban:`) < individual `kv_meta` rows | `PATCH` writes live overrides. YAML-backed keys are re-seeded on restart, while hardcoded-only keys keep their DB override unless the reset flag is on. `server_port` is surfaced as read-only config metadata. | `GET/PATCH /api/settings/config` |
| Onboarding/secrets | Dedicated onboarding wizard | Dedicated onboarding keys and flows | Tokens and setup secrets stay outside the general settings form. | `/api/onboarding/*` |
| Channel provider rules | `onboarding.provider_suffix_map` / `default_provider` | Registry defaults, then YAML entries: add a key, replace its provider, or set its value to `null` to remove that suffix. An empty section preserves registry behavior. | Applied from the server config snapshot (including successful hot reload). Explicit provider selections win. | Channel dispatch and onboarding |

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

Only a single node (`cluster.enabled: false`) or the `cluster.role: hub` node seeds YAML into `kv_meta` at boot. Runner and auto nodes read the hub's seeded values and fail startup until the hub has initialized `server_port` and `runtime-config`; see the ADR's seeding ownership section.

The native clear switches were retired (#7266); old YAML keys are ignored.
Discord `/clear` and `!clear` use the same general session-reset path.

For example, `onboarding.provider_suffix_map: {"-gem": gemini, "-cc": codex, "-gm": null}` adds `-gem`, changes `-cc` to Codex, and removes `-gm`; other registry suffixes remain available. Keys are normalized to lowercase with a leading `-`; channel names still match exactly, and the longest matching suffix wins. Unknown providers and overlapping suffixes produce warnings; invalid provider entries are ignored, preserving any registry entry at that key. Unknown keys under `onboarding` are rejected. `onboarding.default_provider` sets the provider fallback when there is no explicit provider or matching suffix; an invalid value warns and uses the registry default. The offline session-name command still requires a suffix or explicit `--provider`.

Onboarding completion uses `onboarding.guild_id`, then `discord.guild_id`, when the request omits its guild. This preserves an existing runtime `discord.guild_id`; initial setup with no runtime guild saves the selected guild. An explicit request guild wins and updates the runtime guild. Each completion channel can set `category` to a label from `onboarding.default_categories` or a raw Discord category ID; newly created channels receive that `parent_id`, and name-based reuse requires the same category. Existing channels supplied by ID are not moved. Unknown labels or invalid category IDs are rejected before creation. Changing the selected category also changes completion retry identity.

The offline session-name command is reproducible for a fixed configuration: pin `AGENTDESK_CONFIG` when running it from different directories, or pass `--provider` to bypass inference. Without the flag it validates the whole selected config and reports errors, including errors outside `onboarding`; it does not silently route with defaults for an invalid file. Other legacy CLI commands using the graceful loader retain their existing warning-and-fallback behavior on parse errors. `onboarding.provider_options` is a reserved compatibility field with no runtime effect; dashboard picker aliases remain separate from backend routing. Legacy tmux session names without an explicit provider prefix keep their historical registry provider regardless of `default_provider` changes.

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

## Customization

### Custom Agent Templates

During onboarding, you can create custom agents with:
- **Name** — Display name for the agent
- **Description** — One-line purpose description
- **System Prompt** — Full behavioral instructions (can be AI-generated)

Each agent maps to a Discord channel where it receives and responds to tasks.

## CLI Reference

Every subcommand, nested subcommand, flag, and positional argument is generated
from the clap definitions in `src/cli/args.rs`: see
[docs/generated/cli-reference.md](docs/generated/cli-reference.md) (regenerate
with `python3 scripts/generate_cli_reference.py`; CI fails when it drifts).
`agentdesk --help` and `agentdesk <command> --help` print the same information
at runtime.

Frequently used entry points:

```
agentdesk dcserver                               # Start Discord control plane
agentdesk init                                   # Interactive setup wizard
agentdesk doctor [--fix] [--profile quick|deep|security]
agentdesk status                                 # Runtime health summary
agentdesk send --target channel:<ID> --content <TEXT>
agentdesk api GET /api/health                    # Call any API endpoint
agentdesk deploy                                 # Build workspace + promote to release
```

`agentdesk send` requires the local Full server. It uses the configured loopback
port or a loopback `AGENTDESK_API_URL`. The default source is `system` and the
default bot is `announce`. Each invocation gets a new delivery ID. To retry a
specific operation, supply the same `--delivery-id <ID>` on the first attempt
and every retry with the same payload. While the server process retains its
receipts, retries skip confirmed chunks. Check delivery after a lost response
or server restart. The CLI never resends automatically. For outage alerts use
`discord-sendmessage`. For file attachments use `discord-sendfile`.

`agentdesk send-to-agent` posts through the local Full server. With
`--start-turn` it requests a handoff turn without posting an announcement.
`agentdesk force-kill --session-key <KEY> [--retry]` requires the same server
and preserves Herdr executions. All three commands exit with status 1 when
the server cannot be reached.

## API Overview

| Group | What it provides |
|-------|------------------|
| `/api/agents` | Agent configuration, sessions, and turn operations |
| `/api/routines` | Routine configuration, pause/resume, and run history |
| `/api/campaigns` | Campaigns, node updates, and revision history |
| `/api/settings` | General, runtime, and configuration settings |
| `/api/discord` | Authorized Discord messaging and agent handoffs |
| `/api/cluster` | Registered nodes, routing diagnostics, and resource locks |
| `/api/health` and `/api/health/detail` | Public health summary and protected diagnostics |
| `/api/onboarding` | Setup wizard backend |

See the running server's `/api/docs` or the [generated route inventory](docs/generated/route-inventory.md) for the exact endpoints and methods.

## Architecture

One `agentdesk dcserver` process per node serves the HTTP API and dashboard, runs the configured workers, and connects to provider sessions and Discord. Session hosts handle execution and input; the TUI writer tracks output custody and delivery separately. PostgreSQL stores the shared control plane, routine runs, campaign revisions, and cluster leases. On-node runtime state is not a substitute for PostgreSQL backups.

## Limitations

- **Installer is macOS-focused** — The `curl | bash` installer and launchd integration target macOS. Linux systemd and Windows service support exist through `agentdesk init`, but native runtime setup is still a manual path.
- **Node-local provider execution** — Agents run on registered AgentDesk nodes. Each node still needs its own authenticated provider CLIs and local MCP/tooling for the capabilities it advertises.
- **Discord-dependent** — Agent communication requires Discord. There is no built-in alternative messaging backend.
- **Host capabilities differ** — Herdr's transport uses Unix sockets. Confirm the supported session host on each execution device before assigning interactive work there.
- **Single PostgreSQL control plane** — Multiple AgentDesk nodes can share one PostgreSQL instance. Multi-PostgreSQL HA, sharding, and split-brain recovery are outside the current design.
- **Provider CLI required** — AI providers (Claude Code, Codex) must be installed and authenticated on the host machine for agents to function.
- **GitHub integration via CLI** — GitHub features require the `gh` CLI tool to be installed and authenticated.

## Project Structure

| Path | Purpose |
|------|---------|
| `src/config.rs`, `src/config/` | Runtime YAML configuration and reload classes |
| `src/services/session_host/` | Host selection, admission, and provider session operations |
| `src/services/discord/`, `src/services/tui_o/` | Discord intake, turn recovery, and transcript-backed output |
| `src/services/routines/`, `src/services/campaign_execution/` | Routine execution and campaign services |
| `src/server/routes/`, `src/db/` | HTTP API and PostgreSQL persistence |
| `dashboard/` | Web application |
| `docs/`, `scripts/` | Design and operational guides; installer and verification tools |

## Acknowledgments

AgentDesk incorporates and builds upon code from the following projects:

- **[cokacdir](https://github.com/kstost/cokacdir)** (MIT License) — A Rust-based Telegram relay for Claude Code sessions. AgentDesk was originally forked from cokacdir's Telegram relay foundation, then extended with Discord support, session management, tmux lifecycle, and turn bridge functionality.
- **[claw-empire](https://github.com/GreenSheep01201/claw-empire)** (Apache 2.0 License) — Agent avatar sprite images used in the dashboard were sourced from claw-empire.

## License

AgentDesk is licensed under the [MIT License](LICENSE).

You are free to use, modify, and distribute this software, including for commercial purposes. Under the MIT License, redistributions must retain the applicable copyright and permission notices. See [NOTICE](NOTICE) for upstream and other third-party attributions.

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details.
