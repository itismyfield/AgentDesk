# AgentDesk

> AI agent orchestration platform — a single Rust binary that hosts Claude Code, Codex, and Antigravity sessions, connects them to Discord channels, and serves a web dashboard.

AgentDesk lets you run multiple AI coding agents as a coordinated team. Each agent lives in a Discord channel and works inside a hosted terminal session of its provider CLI, so you can talk to it from Discord or type into its terminal directly. Routines, campaigns, and decision requests cover scheduled work, multi-step work, and choices that need a person. Several machines can share one PostgreSQL control plane.

> **Project status.** AgentDesk is being made smaller on purpose. The kanban pipeline, auto-queue, review automation, and JavaScript policy engine that earlier versions of this README described have been retired ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705)). See [Direction](#direction) for what is going away, what stays, and where the code is heading.

## Quick Start

### One-Click Install (macOS)

```bash
curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash
```

This macOS-only installer uses the matching archive from the latest stable release and verifies it against that release's `checksums.txt` before extracting it. If there is no stable release, the installer builds from the repository's `main` branch. Intel Macs build from source at the latest stable release tag because the release matrix has no matching archive. For a source build, install Git, the Rust toolchain (Cargo), Xcode Command Line Tools, and the Node.js version in `.nvmrc` with npm. The installer also requires Python 3 and curl. Archive installs require tar and either `shasum` or `sha256sum`.

A release lookup or download error, a missing expected archive or checksum, or an invalid or mismatched checksum stops installation instead of switching to a source build.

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

When tmux is unavailable, provider turns automatically fall back to `ProcessBackend` instead of tmux sessions. That path still posts ADK session heartbeats every 30 seconds, but live child processes cannot be reattached after a `dcserver` restart. After restart, AgentDesk starts a fresh backend process on the next turn and only restores provider-native session IDs when the underlying CLI supports resume. `ProcessBackend` is scheduled for removal once Herdr hosts every session (see [Direction](#direction)).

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
Create Discord bots in the [Discord Developer Portal](https://discord.com/developers/applications). AgentDesk uses three distinct bot identities — each with its own Discord application and token:

| Bot key | Role | Required Permissions |
|---------|------|---------------------|
| **`announce`** | Authoritative trigger source: agent-to-agent messages and handoffs routed through `/api/discord/send` and `agentdesk send-to-agent`. Other agent bots treat its messages as turn triggers. | Administrator (simplest) or Send Messages + Manage Messages + Manage Channels + Manage Roles |
| **`notify`** | Informational notifications only — issue announcement cards and system alerts. Its user id is intentionally NOT in `allowed_bot_ids`, so its messages do not trigger agent turns. | Send Messages, Read Message History |
| **Per-provider** (`claude`, `codex`, …) | User-facing bots humans @-mention in agent channels. When a user posts in a channel mapped to one of these bots, AgentDesk runs a turn for that provider. Add one bot per provider you plan to use. | Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads (the wizard's generated invite includes all of these) |

**Important:** On the Bot tab for every application, enable the **MESSAGE CONTENT** Privileged Gateway Intent. Without this, bots cannot read message content and will not function properly.

After entering and validating each bot token, the wizard generates OAuth2 invite links with the correct permissions pre-configured — just click to invite each bot to your Discord server.

### Step 2: Provider Verification
The wizard checks whether Claude Code or Codex CLI is installed and authenticated on your machine. If not, it provides installation and login instructions. Provider setup is **not required** to complete onboarding — you can configure it later.

#### Claude TUI Hosting Security Note
When AgentDesk hosts Claude Code through the Claude TUI session path, it starts the CLI with `--dangerously-skip-permissions` so the Discord relay can drive the interactive TUI without repeated local permission prompts. Treat the configured working directory as the security boundary for that hosted process: use a dedicated worktree or workspace for each task, and do not point hosted sessions at broad home, credential, or operator directories.

Prompt submission also rejects terminal control characters before it writes to the TUI. Newline, carriage return, and tab are allowed for normal prompt text, but escape sequences such as bracketed paste markers (`\x1b[200~` / `\x1b[201~`), DEL, and C1 controls are blocked before literal send or tmux paste-buffer paths can relay them.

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

### Agents in Discord Channels
- **One channel per agent and provider** — Each agent binds a Discord channel per provider under `agents[].channels`, with its own workspace and prompt file. The same agent role can run on Claude and Codex side by side.
- **Providers** — Claude Code, Codex, and Antigravity (`agy`). Channel-name suffixes choose the provider by default (`-cc`, `-cdx`, `-ag`); `onboarding.provider_suffix_map` changes them. Gemini, Grok, OpenCode, and Qwen were removed: config entries that still name them load unchanged but never run.
- **Session control from Discord** — Slash commands such as `/model`, `/effort`, `/fast`, `/compact`, `/clear`, `/stop`, `/resume`, `/restart`, `/status`, `/usage`, `/skill`, `/node`, and `/help` act on the channel's session.
- **Queued input** — Messages that arrive while an agent is working wait in a per-channel queue (`/api/channels/{id}/queued-inputs`, `/cancel-queued`). A running turn can be cancelled with `/stop` or `POST /api/turns/{channel_id}/cancel`.

### Multi-Bot Architecture
Each bot identity has a distinct role so message intent stays unambiguous:

- **`announce`** is the authoritative trigger source. It posts agent-to-agent messages and handoffs routed through `/api/discord/send`. Other agent bots accept its messages as turn triggers when its user id is listed under `auth.allowed_bot_ids`.
- **`notify`** delivers informational notifications — issue announcement cards and system alerts. Its user id is intentionally omitted from `allowed_bot_ids`, so its posts never trigger an agent turn.
- **Per-provider bots** (`claude`, `codex`, optionally `antigravity`) are the user-facing identities humans @-mention in agent channels. A user message in a channel mapped to one of these bots starts a turn for that provider.

### Hosted Terminal Sessions
Claude Code and Codex run as interactive terminal (TUI) sessions (`providers.<provider>.runtime: tui`) inside a session host, not as child processes of the server.

- **Session hosts** — Herdr and tmux both implement the `InteractiveSessionHost` abstraction in `src/services/session_host/`. The `session_hosts:` section chooses the host per channel. Herdr turn execution is opt-in through `runtime.herdr_turn_enabled` (Claude) and `runtime.herdr_codex_turn_enabled` (Codex). `agentdesk herdr status` reports the Herdr side.
- **Terminal and Discord are one conversation** — Input typed directly into the provider TUI is picked up and shown in the channel as a turn, and its output is relayed like a turn that started in Discord. Bringing Herdr to full parity with tmux here is tracked in [#8128](https://github.com/itismyfield/AgentDesk/issues/8128).
- **Output relay** — The `tui_o` relay (`src/services/tui_o/`) writes session output to the channel. Its optional `tui_o:` config section covers writer channels, tool cards, turn mode, and an alert channel.
- **Restart behavior** — Sessions live in the host, so restarting `agentdesk dcserver` does not end them.
- **Antigravity** — `agy` channels run through the stream-JSON CLI path (`src/services/stream_json_cli/`). An ACP-based path (`agy_acp:`) exists and is off by default.

### Routines
Routines are JavaScript files that register with `agentdesk.routines.register({...})` and run in an embedded QuickJS runtime. Each `tick(ctx)` decides whether to skip, finish, or hand a prompt to an agent.

- **Triggers** — Schedules, check executables (`metadata.check`), and token webhooks (`metadata.hook`). See [conditional routine triggers](docs/routines/conditional-triggers.md).
- **Storage** — Routines need PostgreSQL and are disabled until `routines.enabled: true`.
- **Operation** — `/api/routines/*` covers attach, pause, resume, run-now, run history, and session reset. The dashboard has a Routines page.

### Campaigns
A campaign is a durable ledger of work nodes and dependency edges, stored as one atomic revision in PostgreSQL. It lets multi-step work continue after a clear, a compaction, a quota stop, a provider switch, or a server restart. See the [campaign ledger](docs/campaign-ledger.md).

- `/api/campaigns` reads and writes the ledger and its history.
- `/api/server-campaigns` runs server-side campaigns from pipeline templates, with validation, commands, and events.

### Decision Requests
An agent can ask a person to choose. `agentdesk decision ask` (or `POST /api/decisions`) stores a decision request with its options, and `agentdesk decision get` reads it back. Publishing the request to a Discord forum thread and delivering the selection to the requesting agent are still being wired ([#8211](https://github.com/itismyfield/AgentDesk/issues/8211)); see the [Decision forum design](docs/decision-forum.design.md).

### Multinode Runtime
AgentDesk can run multiple release instances against one PostgreSQL control plane. Each node advertises identity, labels, and capabilities, while PostgreSQL leases prevent duplicate cluster-wide side effects.

- **Hub and runners** — The hub coordinates shared work and can also execute agents. Runners execute assigned work. Each device keeps a stable `cluster.instance_id`, and `/api/cluster/nodes` reports its current role. The dashboard displays **Hub / Runner** for `hub / runner` and the separate feature modes **Full features / Execution only** for `full / runner`. See the [terminology and configuration guide](docs/operations/node-terminology.md).
- **Agent roster ownership** — In cluster mode, exactly one node should be configured as `cluster.role: hub`; that configured hub owns the destructive config-to-DB agent roster sync. All-`auto` clusters can elect a runtime hub, but startup roster sync is intentionally disabled on `auto` nodes so agent edits can appear frozen.
- **Preferred execution device** — Select a device for an agent's new Discord sessions, or use the default policy. Existing sessions keep their owner. A single installation with clustering disabled is displayed as **This computer · Standalone**.
- **Requirement-aware routing** — Work is routed by comparing required labels and [execution requirements](docs/operations/execution-requirements.md) against what each node advertises. `/api/cluster/routing-diagnostics` records why a node was ineligible.
- **Leases and claims** — PostgreSQL leases and claims keep two nodes from processing the same work item or holding the Discord gateway at the same time.
- **Exclusive resource locks** — `/api/cluster/resource-locks*` serializes node-local resources such as Unreal Editor, MCP endpoints, and project-level test execution.
- **Issue-as-spec phase evidence** — `issue_specs` and `test_phase_runs` connect GitHub issue acceptance criteria to deterministic phase runs, and `/api/cluster/test-phase-runs/evidence` returns the latest passing evidence for a phase and PR head SHA.
- **Regression coverage** — `.github/workflows/ci-nightly.yml` runs the `multinode_regression` job; the physical MacBook + Mac mini smoke plan lives in `docs/agent-maintenance/multinode-two-node-smoke.md`.

### Memory, MCP, and GitHub
- **Memory** — `memory.backend` selects file-based memory or a Memento MCP server (`auto`, `file`, or `memento`). `/api/memory/recall`, `/remember`, and `/forget` expose it over HTTP.
- **MCP servers** — The top-level `mcp_servers:` registry is the runtime MCP catalog; `agentdesk config sync-mcp` syncs it to provider MCP settings.
- **GitHub** — Repositories listed under `github.repos` are synced through the `gh` CLI. The API can create and close issues and summarize pull requests.

### Web Dashboard
A React dashboard served from the same binary. Its pages are Home, Agents, Campaigns, Routines, Stats, Audit, Settings, and Release notes, plus the onboarding wizard.

## Direction

AgentDesk is planned in the open: goals and decisions are recorded in this repository's GitHub issues (most are written in Korean). This section summarizes them as of December 2026. The linked issues are the source of truth.

### 1. Less Code, Same Features
- **Staged reduction** — Product Rust code is being cut from roughly 870k lines (early December 2026) through gates at 550k, 420k, and 350k lines ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705), [#9307](https://github.com/itismyfield/AgentDesk/issues/9307)). Deletions come first, then redesign.
- **Removing a feature is a separate decision** — Shrinking code while keeping behavior and dropping a feature are tracked apart. Dropping a feature needs an explicit owner decision. No new code goes into a path that is scheduled for deletion.
- **Kept for good** — Antigravity (`agy`), multinode, mirroring terminal direct input, Windows, `/model`, and TUI mode ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)).
- **Retired** — The kanban card flow, the old dispatch and auto-queue, review automation, the QuickJS policy engine with its `policies/` files, the Gemini, Grok, OpenCode, and Qwen providers, and the Kakao calendar integration ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705), [#8466](https://github.com/itismyfield/AgentDesk/issues/8466)). Leftovers that are still in the tree, such as the `kanban:` config section, go with the remaining deletion bundles.

### 2. One Session Host
- **Herdr everywhere** — Herdr becomes the single managed session host for threads, API turns, routines, Windows, and `agy` ([#8963](https://github.com/itismyfield/AgentDesk/issues/8963)).
- **tmux, pipe mode, and `ProcessBackend` retire** — tmux goes once Herdr matches what users see with tmux ([#8128](https://github.com/itismyfield/AgentDesk/issues/8128), [#8709](https://github.com/itismyfield/AgentDesk/issues/8709)). Pipe mode and `ProcessBackend` are deleted. The session-host abstraction stays so that another host can be added as one implementation ([#7583](https://github.com/itismyfield/AgentDesk/issues/7583)).
- **State from hooks, not from the screen** — Busy, stopped, and idle are judged from provider hooks and transcripts instead of reading the terminal screen ([#8081](https://github.com/itismyfield/AgentDesk/issues/8081)).
- **Antigravity over ACP** — `agy` channels move to `agy acp` so they survive restarts ([#8339](https://github.com/itismyfield/AgentDesk/issues/8339)).
- **Structured streams later** — Driving Claude and Codex over structured streams may be added as another host implementation. It is not rushed, and interactive TUI mode stays ([#8834](https://github.com/itismyfield/AgentDesk/issues/8834)).

### 3. One Path for Each Job
- **Input and output** — One inbox, one owner per channel, and one way to start a turn; one delivery ledger and one publisher per channel ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)). The old `turn_bridge` and inflight path is deleted ([#7651](https://github.com/itismyfield/AgentDesk/issues/7651)).
- **Routines** — Shrink to "a condition plus one channel input" ([#8216](https://github.com/itismyfield/AgentDesk/issues/8216)), finish without a person stepping in ([#8965](https://github.com/itismyfield/AgentDesk/issues/8965)), and run on a chosen node ([#8966](https://github.com/itismyfield/AgentDesk/issues/8966)).
- **Campaigns** — A single campaign engine: the server records node state and grants launches, and the rules live in scripts ([#7438](https://github.com/itismyfield/AgentDesk/issues/7438)).
- **CLI and Discord surface** — CLI commands become clients of the HTTP API ([#8981](https://github.com/itismyfield/AgentDesk/issues/8981)). The Discord DM feature is removed and owner alerts move to another path ([#8813](https://github.com/itismyfield/AgentDesk/issues/8813)).
- **State boundary** — Metadata, history, and configuration live in PostgreSQL. The per-turn hot path, local recovery, terminal direct input, and node liveness stay on the node ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)).

### 4. Code an Agent Can Change Safely
- **Predictable reach** — The architecture goal is that, before changing one place, an AI agent can tell what it has to read and which behavior will change ([#9283](https://github.com/itismyfield/AgentDesk/issues/9283)).
- **Ratchets, not a rewrite** — Four counts may not grow: tables written by more than one area, functions that take the shared `SharedData` state, locked global statics, and the size of the largest dependency cycle. New engine code goes into new crates that own their tables and carry no Discord types ([#9283](https://github.com/itismyfield/AgentDesk/issues/9283), [#9295](https://github.com/itismyfield/AgentDesk/issues/9295)).
- **Accepted by observed behavior** — Changes are judged from outside: end-to-end runs against a fake Discord in PR CI, live end-to-end runs, and nightly transcript replay ([#8324](https://github.com/itismyfield/AgentDesk/issues/8324), [#8120](https://github.com/itismyfield/AgentDesk/issues/8120)).

### 5. Open Goals
These are open issues, not commitments: turn progress that shows up in Discord promptly ([#8964](https://github.com/itismyfield/AgentDesk/issues/8964)), failures that never stall silently ([#8962](https://github.com/itismyfield/AgentDesk/issues/8962)), built-in secretary behavior ([#8540](https://github.com/itismyfield/AgentDesk/issues/8540)), a hand-off to your phone when an agent is stuck ([#9014](https://github.com/itismyfield/AgentDesk/issues/9014)), two-way integration with external agent services ([#9227](https://github.com/itismyfield/AgentDesk/issues/9227)), and prompts that can be edited outside the code ([#8967](https://github.com/itismyfield/AgentDesk/issues/8967)).

## Configuration

### agentdesk.yaml

The main configuration file at `~/.adk/release/config/agentdesk.yaml`. [`agentdesk.example.yaml`](agentdesk.example.yaml) is the fuller annotated sample.

```yaml
server:
  port: 8791              # HTTP server port
  host: "0.0.0.0"         # Bind address
  auth_token: "secret"    # Optional API authentication token

discord:
  bots:
    announce:                       # Authoritative trigger bot — agent-to-agent sends, /api/discord/send
      token: "your-announce-bot-token"
      description: Announce
      agent: announce
    notify:                         # Informational bot — never triggers a turn
      token: "your-notify-bot-token"
      description: Notify
      agent: notify
    claude:                         # Per-provider user-facing bot for Claude Code
      token: "your-claude-bot-token"
      description: Claude
      provider: claude
      auth:
        allowed_bot_ids: [<announce-user-id>]   # accept turns triggered by announce-bot
        allow_all_users: true
    codex:                          # Per-provider user-facing bot for Codex
      token: "your-codex-bot-token"
      description: Codex
      provider: codex
      auth:
        allowed_bot_ids: [<announce-user-id>]
        allow_all_users: true
  guild_id: "your-guild-id"
  owner_id: 123456789012345678

providers:
  claude:
    runtime: tui                    # interactive terminal session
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
        id: "channel-id"
        name: my-agent-cc
        workspace: ~/.adk/release/workspaces/my-project
        prompt_file: ~/.adk/release/config/agents/my-agent.prompt.md
      codex:
        id: "channel-id"
        name: my-agent-cdx
        workspace: ~/.adk/release/workspaces/my-project
    avatar_emoji: "🔧"

# Optional: run channels on a Herdr endpoint. Restart required.
# Enable runtime.herdr_turn_enabled (Claude) and runtime.herdr_codex_turn_enabled (Codex) with it.
# session_hosts:
#   herdr:
#     default_endpoint: example-local
#     endpoints:
#       example-local:
#         execution_node: example-main-node
#         socket_path: /example/herdr/herdr.sock
#         herdr_home: /example/herdr
#         herdr_session: agentdesk
#   tmux_channels: ["123456789012345679"]   # channels that stay on tmux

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

# Optional JavaScript routines. Requires PostgreSQL.
# routines:
#   enabled: true
#   dir: "./routines"
#   tick_interval_secs: 30

# Optional multinode runtime identity. Nodes that share the same PostgreSQL
# database coordinate through runner heartbeats, advisory hub leases,
# work claims, and resource locks.
cluster:
  enabled: true
  instance_id: example-main-node   # use a unique value per host, e.g. example-worker-node
  role: hub                     # Hub; auto | hub | runner; legacy leader/worker values also load
  runtime_profile: full            # Full features; runner selects Execution only
  heartbeat_interval_secs: 10
  lease_ttl_secs: 30
  labels: [example-main, release]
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

config_hot_reload: true             # validated edits to this file apply without a restart where the field allows it
```

The `policies:` and `review:` sections and `kanban.manager_channel_id` belonged to the retired policy engine and kanban flow. Remove them from older config files.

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

For example, `onboarding.provider_suffix_map: {"-ai": antigravity, "-cc": codex, "-ag": null}` adds `-ai`, changes `-cc` to Codex, and removes `-ag`; other registry suffixes remain available. Keys are normalized to lowercase with a leading `-`; channel names still match exactly, and the longest matching suffix wins. Unknown providers and overlapping suffixes produce warnings; invalid provider entries are ignored, preserving any registry entry at that key. Unknown keys under `onboarding` are rejected. `onboarding.default_provider` sets the provider fallback when there is no explicit provider or matching suffix; an invalid value warns and uses the registry default. The offline session-name command still requires a suffix or explicit `--provider`.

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

### Writing a Routine

Put a `.js` file in the directory named by `routines.dir`. This routine runs a check script and hands the agent a prompt only when the check reports something new:

```javascript
agentdesk.routines.register({
  name: "New alert",
  metadata: {
    check: { entrypoint: "checks/new-alert.sh" },
  },
  tick(ctx) {
    if (ctx.trigger?.exitCode !== 0) return { action: "skip", reason: "check_failed" };
    const seen = ctx.trigger.stdout.trim();
    if (!seen || seen === ctx.checkpoint?.seen) return { action: "skip", reason: "same_detection" };
    return { action: "agent", prompt: `Review alert ${seen}`, checkpoint: { seen } };
  },
});
```

Check windows, once-per-window runs, and token webhooks are described in [conditional routine triggers](docs/routines/conditional-triggers.md).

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
agentdesk herdr status                           # Herdr session host state
agentdesk send --target channel:<ID> --content <TEXT>
agentdesk decision ask --json-file <FILE>        # Store a decision request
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

Use the same HTTP API for agent records from the CLI:

```sh
agentdesk api POST /api/agents '{"id":"planner","name":"Planner","provider":"claude"}'
agentdesk api GET /api/agents/planner
agentdesk api PATCH /api/agents/planner '{"name":"Project Planner"}'
```

Registration returns HTTP 201. Repeating the same ID returns HTTP 409 with
`already_exists` without overwriting the agent, even if the new body differs.
Use GET to check a previous registration and PATCH to make an explicit edit.
These CLI calls require a running API; they never fall back to editing files
or PostgreSQL. For managed workspace and channel setup, use
[`POST /api/agents/setup`](docs/agents/project-agentfactory-rewrite.md).

## API Overview

AgentDesk exposes 213 HTTP routes; the generated list is [docs/generated/route-inventory.md](docs/generated/route-inventory.md). Key groups:

| Group | Endpoints | Description |
|-------|-----------|-------------|
| `/api/agents` | CRUD + turns, skills, timeline | Agent management |
| `/api/sessions`, `/api/dispatched-sessions` | List, output, force-kill, resume-previous, cleanup | Agent runtime sessions |
| `/api/channels`, `/api/turns` | Queued inputs, clear, watcher state, turn cancel | Per-channel turn control |
| `/api/routines` | Attach, pause, resume, run-now, runs, session reset, webhooks | Routines |
| `/api/campaigns`, `/api/server-campaigns` | Ledger, history, pipeline templates, commands, events | Campaigns |
| `/api/decisions` | Ask, read | Decision requests |
| `/api/cluster` | Nodes, routing diagnostics, resource locks, work claims, issue specs, phase evidence | Multinode coordination |
| `/api/settings` | Company + config/runtime subroutes | Platform configuration surfaces |
| `/api/github` | Repo sync, issue create, PR summary | GitHub integration |
| `/api/discord` | `/send`, `/send-to-agent`, `/send-dm`, channel messages, bindings. Legacy top-level `/api/send*` aliases were removed. | Discord access layer |
| `/api/memory` | Recall, remember, forget | Agent memory |
| `/api/health` | Public safe health summary | Service status |
| `/api/health/detail` | Authenticated/local detailed diagnostics | Provider/runtime diagnostics |
| `/api/onboarding` | Status, validate, complete | Setup wizard backend |
| `/api/docs` | Endpoint discovery + category drill-down | Self-documenting API |
| `/ws` | WebSocket | Live dashboard updates |

Full API documentation is available at `/api/docs` when the server is running, with category-based grouping and parameter details.

## Architecture

```
        Discord                Browser               CLI
           │                      │                    │
┌──────────┴──────────────────────┴────────────────────┴──────────┐
│                     AgentDesk binary (Rust)                      │
│                                                                  │
│  ┌──────────┐  ┌───────────────┐  ┌────────────┐  ┌───────────┐  │
│  │ Discord  │  │ Turn          │  │ HTTP + WS  │  │ GitHub    │  │
│  │ gateway  │  │ orchestration │  │ server     │  │ sync      │  │
│  │(serenity)│  │ + output relay│  │ (axum)     │  │ (gh)      │  │
│  └────┬─────┘  └───────┬───────┘  └─────┬──────┘  └─────┬─────┘  │
│       │                │                │               │        │
│  ┌────┴────────────────┴────────────────┴───────────────┴─────┐  │
│  │  Routines · Campaigns · Decision requests · Cluster · Memory │  │
│  └────┬────────────────┬──────────────────────────────────────┘  │
│       │                │                                         │
│  ┌────┴─────┐   ┌──────┴────────────────────┐                    │
│  │ Database │   │ Session hosts             │                    │
│  │(Postgres)│   │ Herdr · tmux (retiring)   │                    │
│  └──────────┘   └──────┬────────────────────┘                    │
└────────────────────────┼─────────────────────────────────────────┘
                         │
          Provider CLIs: Claude Code · Codex · Antigravity
```

The dashboard is a static React build served by the HTTP server. [`ARCHITECTURE.md`](ARCHITECTURE.md) is the contributor guide to modules and layers.

### Design Principles
1. **Single Binary** — One Rust binary; PostgreSQL is the only required external runtime dependency
2. **Single Process Per Node** — Each node is one `agentdesk dcserver` process; multinode coordination is persisted in PostgreSQL rather than a sidecar coordinator
3. **Single Database Control Plane** — PostgreSQL holds the shared state (agents, sessions, routines, campaigns, decision requests, kv_meta, worker nodes, resource locks, phase evidence). The old SQLite-only test feature was retired after the #868 / #1239 / #3035 cutovers; SQLite compatibility files are migration inputs, not a live runtime backend.
4. **Sessions Outside the Server** — Provider CLIs run in a session host, so the server can restart without ending agent sessions
5. **Self-Contained** — No Node.js, Python, or other runtimes needed at deploy time
6. **No Policy VM** — Product behavior is Rust; the only embedded scripting is the routine runtime

## Limitations

- **Installer is macOS-focused** — The `curl | bash` installer and launchd integration target macOS. Linux systemd and Windows service support exist through `agentdesk init`, but native runtime setup is still a manual path.
- **Node-local provider execution** — Agents run on registered AgentDesk nodes. Each node still needs its own authenticated provider CLIs and local MCP/tooling for the capabilities it advertises.
- **Discord-dependent** — Agent communication requires Discord. There is no built-in alternative messaging backend.
- **Two session hosts during the transition** — tmux and Herdr are both supported today, and they do not yet behave identically in every entry point ([#8128](https://github.com/itismyfield/AgentDesk/issues/8128)). Without either, a backend process mode keeps heartbeats but cannot reattach to live processes after a restart; that mode is scheduled for removal.
- **Leftovers from retired features** — Some configuration keys, tables, and documents still mention kanban, dispatch, or policies until the remaining deletion bundles land. [`FEATURES.md`](FEATURES.md) marks its retired sections at the top.
- **Single PostgreSQL control plane** — Multiple AgentDesk nodes can share one PostgreSQL instance. Multi-PostgreSQL HA, sharding, and split-brain recovery are outside the current design.
- **Provider CLI required** — AI providers (Claude Code, Codex, Antigravity) must be installed and authenticated on the host machine for agents to function.
- **GitHub integration via CLI** — GitHub features require the `gh` CLI tool to be installed and authenticated.

## Project Structure

```
AgentDesk/
├── src/                        # Rust source
│   ├── main.rs                 # Entry point + CLI dispatch
│   ├── config.rs               # YAML configuration
│   ├── cli/                    # CLI commands (dcserver, init, client)
│   ├── db/                     # PostgreSQL schema helpers, migrations, typed queries
│   ├── domain/                 # Provider catalog and shared domain types
│   ├── github/                 # Issue sync
│   ├── server/                 # Axum HTTP server + WebSocket
│   │   └── routes/             # HTTP route handlers (list: docs/generated/route-inventory.md)
│   └── services/               # Provider integrations + platform abstractions
│       ├── discord/            # Serenity/Poise gateway, router, recovery
│       ├── session_host/       # Session host abstraction (Herdr, tmux)
│       ├── tui_o/              # Session output relay
│       ├── routines/           # Routine loader and runtime
│       ├── campaign_execution/ # Campaign execution
│       ├── decision_gate/      # Decision requests
│       ├── cluster/            # Multinode coordination
│       └── turn_orchestrator.rs # Turn lifecycle management
├── crates/                     # Workspace crates (adk-base, adk-discord, adk-engine, adk-runtime, adk-store, …)
├── dashboard/                  # React + TypeScript dashboard
├── docs/                       # ADRs and design documents
└── scripts/                    # Install, build, deploy, verify scripts
```

## Acknowledgments

AgentDesk incorporates and builds upon code from the following projects:

- **[cokacdir](https://github.com/kstost/cokacdir)** (MIT License) — A Rust-based Telegram relay for Claude Code sessions. AgentDesk was originally forked from cokacdir's Telegram relay foundation, then extended with Discord support, session management, tmux lifecycle, and turn bridge functionality.
- **[claw-empire](https://github.com/GreenSheep01201/claw-empire)** (Apache 2.0 License) — Agent avatar sprite images used in the dashboard were sourced from claw-empire.

## License

AgentDesk is licensed under the [MIT License](LICENSE).

You are free to use, modify, and distribute this software, including for commercial purposes. Under the MIT License, redistributions must retain the applicable copyright and permission notices. See [NOTICE](NOTICE) for upstream and other third-party attributions.

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details.
