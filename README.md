# AgentDesk

> AI agent orchestration platform — a single Rust binary that hosts Claude Code, Codex, and Antigravity sessions, connects them to Discord channels, and serves a web dashboard.

AgentDesk lets you run multiple AI coding agents as a coordinated team. Each agent lives in a Discord channel and works inside a hosted terminal session of its provider CLI, so you can talk to it from Discord or type into its terminal directly. Routines, campaigns, and decision requests cover scheduled work, multi-step work, and choices that need a person. Several machines can share one PostgreSQL control plane.

> **Project status.** AgentDesk is being made smaller on purpose. The kanban pipeline, auto-queue, review automation, and JavaScript policy engine that earlier versions of this README described have been retired ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705)). See [Direction](#direction) for what is going away, what stays, and where the code is heading.

## Quick Start

### One-Click Install (macOS)

Prepare a running PostgreSQL server and an empty database used only by this installation. The installer does not install PostgreSQL or create the database. The server creates its tables on first start, so do not point a test install at a database that another AgentDesk uses.

```bash
curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh |
  AGENTDESK_INSTALL_DATABASE_URL='postgres://user:password@127.0.0.1:5432/dbname' bash
```

Percent-encode special characters in the user name, password, and database name. URL options such as `?sslmode=` are not supported. A new install stops before changing anything if the URL is missing or invalid. When `config/agentdesk.yaml` already exists, the installer ignores the URL and leaves the file unchanged.

On macOS, the installer uses the matching archive from the latest stable [GitHub release](https://github.com/itismyfield/AgentDesk/releases) and verifies it against that release's `checksums.txt` before extracting it. If there is no stable release, the installer builds from the repository's `main` branch. Intel Macs build from source at the latest stable release tag because the release matrix has no matching archive. For a source build, install Git, the Rust toolchain (Cargo), Xcode Command Line Tools, and the Node.js version in `.nvmrc` with npm. The installer also requires Python 3 and curl. Archive installs require tar and either `shasum` or `sha256sum`.

A release lookup or download error, a missing expected archive or checksum, or an invalid or mismatched checksum stops installation instead of switching to a source build.

This will:
1. Download and verify the matching release archive or build from source
2. Install the binary, dashboard assets, and bundled runtime files under `~/.adk/release/`
3. Create `~/.adk/release/config/agentdesk.yaml` with the database settings, readable only by you, on a fresh install without replacing existing config
4. Register and start the per-user launchd service
5. Verify the new server is ready, then open the local dashboard for onboarding

Set `AGENTDESK_INSTALL_REPO` or `AGENTDESK_INSTALL_DIR` before running the installer when you need to test a fork or install into a sandboxed runtime root. Non-default install roots get an isolated launchd label and a derived non-8791 loopback port automatically; set `AGENTDESK_LAUNCHD_LABEL` or `AGENTDESK_INSTALL_PORT` only when you need explicit values. The default install root keeps the existing `com.agentdesk.release` label path so the bootstrap remains compatible with the current published release binary.

For a portable operator scaffold before wiring real Discord or connector secrets, run:

```bash
python3 scripts/operator-init-portable.py --root ~/.adk/release
```

The helper writes `config/agentdesk.yaml`, prompt stubs, workspace directories, and `config/launchd.env.example` without embedding machine-specific `/Users/<name>` paths in repository templates. Use `--with-obsidian-stubs` only when you want local placeholder directories for the optional Obsidian connector.

### Windows and Linux Native Runtime

On Linux x86_64, once a stable release is available, the installer downloads and verifies the archive and unpacks it into a new or empty directory. It requires Bash, Python 3.9+, curl, tar, GNU mv and either sha256sum or shasum. It leaves configuration and service startup to onboarding. Use an empty PostgreSQL database dedicated to this installation.

```bash
curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash
```

The default directory is `~/.adk/release`. To choose another location, set `AGENTDESK_INSTALL_DIR` for Bash. After a successful install, run the printed commands and continue at step 2 below. If there is no stable release, follow **Build from Source**. A failed download or checksum verification stops the installer before extraction.

For Windows or a manual Linux install, use the instructions below.

The release workflow targets these archives; check [GitHub Releases](https://github.com/itismyfield/AgentDesk/releases) for availability:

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

1. Extract only the verified archive. Keep the bundled files together. In each shell, change to the directory containing the executable and `dashboard/dist`, then run `export AGENTDESK_ROOT_DIR="$PWD"` on Linux or `$env:AGENTDESK_ROOT_DIR = $PWD.Path` in PowerShell.
2. Start every AgentDesk command below and in the guide with `./agentdesk` on Linux or `.\agentdesk.exe` in PowerShell. Run `guide onboarding` to open the guide and `onboarding` to check status. Follow the guide to validate and apply [private JSON input](docs/onboarding.md) and choose a memory option.
3. Register and start the service as directed or run `dcserver` in the foreground in a second shell set up as in step 1. Once ready, rerun `onboarding`, verify the first reply as directed, and run `doctor` to check the host runtime. To allow a service restart, use `doctor --fix --allow-restart`.

For a native Windows runner joining an existing cluster, follow [Windows ACP and runner join](docs/onboarding.md#windows-acp-and-runner-join) before selecting a test channel.

Installing the native binary does not configure an interactive session host. For a managed Claude or Codex terminal on Unix, see [Hosted Terminal Sessions](#hosted-terminal-sessions). A turn that requires a managed terminal does not switch to a headless provider CLI when its host is unavailable.

### Build from Source

Use Git and the Rust toolchain (Cargo) on your platform. Build the dashboard with the Node.js version in `.nvmrc` and npm.

```bash
git clone https://github.com/itismyfield/AgentDesk.git
cd AgentDesk
cargo build --release --bin agentdesk

# Verify the dashboard with the same command CI uses (Node >=22)
./scripts/verify-dashboard.sh

# Inspect setup, then supply the required JSON using the guide
./target/release/agentdesk guide onboarding
./target/release/agentdesk onboarding
```

On Windows: run the same Git and Cargo commands, use `bash ./scripts/verify-dashboard.sh` from Git Bash, then run `.\target\release\agentdesk.exe onboarding` in PowerShell.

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

For setup without the dashboard, start with `agentdesk guide onboarding`. Use `agentdesk onboarding` to inspect progress and [provide private JSON](docs/onboarding.md) through stdin or a 0600 file. Re-run it after an interruption. Once the service responds, send a unique question in the linked channel. Run `agentdesk discord read <CHANNEL_ID> --after <QUESTION_ID>` and check the provider bot’s answer.

On macOS the installer opens the local dashboard for onboarding after the new server is ready. The default address is `http://127.0.0.1:8791`; it can differ for custom install roots. Keep it bound to loopback by default and follow the [authenticated remote dashboard guide](docs/operations/remote-dashboard-auth.md) for access from another machine. The onboarding wizard walks you through:

### Step 1: Discord Bot Setup
In the [Discord Developer Portal](https://discord.com/developers/applications), create a `command` bot and one bot per provider. Give each bot its own application and token.

| Bot key | Role | Required Permissions |
|---------|------|---------------------|
| **`command`** | Authoritative trigger source: agent-to-agent messages and handoffs routed through `/api/discord/send` and `agentdesk send-to-agent`. Other agent bots treat its messages as turn triggers. Send requests still accept `announce` as an alias for `command`; its credential file is `credential/command_bot_token`. | Administrator (simplest) or Send Messages + Manage Messages + Manage Channels + Manage Roles |
| **`notify`** (optional) | Sends issue announcements and system alerts. Its user ID is omitted from `allowed_bot_ids`, so its messages do not trigger agent turns. | Send Messages, Read Message History |
| **Per-provider** (`claude`, `codex`, …) | User-facing bots humans @-mention in agent channels. When a user posts in a channel mapped to one of these bots, AgentDesk runs a turn for that provider. Add one bot per provider you plan to use. | Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads (the wizard's generated invite includes all of these) |

**Important:** On the Bot tab for every application, enable the **MESSAGE CONTENT** Privileged Gateway Intent. Without this, bots cannot read message content and will not function properly.

After entering and validating each bot token, the wizard generates OAuth2 invite links with the correct permissions pre-configured — just click to invite each bot to your Discord server.

### Step 2: Provider Verification
Run the command for each selected provider as the OS user who will run AgentDesk. Check that the provider replies with `READY`. If it asks you to sign in, follow the steps on that line and retry.

- Codex — `codex exec --skip-git-repo-check "Reply with only READY"`. Sign in with `codex login`. If Codex asks you to sign in again, run `codex logout` followed by `codex login`.
- Claude — `claude -p "Reply with only READY"`. Sign in with `claude auth login`.
- Antigravity — `agy -p "Reply with only READY"`. Sign in with `agy login`.

Rerun setup after resolving any CLI, PostgreSQL or terminal engine errors.

#### Claude TUI Hosting Security Note
When AgentDesk hosts Claude Code through the Claude TUI session path, it starts the CLI with `--dangerously-skip-permissions` so the Discord relay can drive the interactive TUI without repeated local permission prompts. Treat the configured working directory as the security boundary for that hosted process: use a dedicated worktree or workspace for each task, and do not point hosted sessions at broad home, credential, or operator directories.

Prompt submission also rejects terminal control characters before it writes to the TUI. Newline, carriage return, and tab are allowed for normal prompt text, but escape sequences such as bracketed paste markers (`\x1b[200~` / `\x1b[201~`), DEL, and C1 controls are blocked before any text reaches the TUI.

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

See [FEATURES.md](FEATURES.md) for operational boundaries and [the generated route inventory](docs/generated/route-inventory.md) for supported endpoints.

### Agents in Discord Channels
- **One channel per agent and provider** — Each agent binds a Discord channel per provider under `agents[].channels`, with its own workspace and prompt file. The same agent role can run on Claude and Codex side by side.
- **Providers** — Claude Code, Codex, and Antigravity (`agy`). Channel-name suffixes choose the provider by default (`-cc`, `-cdx`, `-ag`); `onboarding.provider_suffix_map` changes them. Gemini, Grok, OpenCode, and Qwen were removed: config entries that still name them load unchanged but never run.
- **Session control from Discord** — Slash commands such as `/model`, `/effort`, `/fast`, `/compact`, `/clear`, `/stop`, `/resume`, `/restart`, `/status`, `/usage`, `/skill`, `/node`, and `/help` act on the channel's session.
- **Queued input** — Messages that arrive while an agent is working wait in a per-channel queue (`/api/channels/{id}/queued-inputs`, `/cancel-queued`). A running turn can be cancelled with `/stop` or `POST /api/turns/{channel_id}/cancel`.

### Multi-Bot Architecture
Each bot identity has a distinct role so message intent stays unambiguous:

- **`command`** is the authoritative trigger source. It posts agent-to-agent messages and handoffs routed through `/api/discord/send`. Other agent bots accept its messages as turn triggers when its user id is listed under `auth.allowed_bot_ids`.
- **`notify`** delivers informational notifications — issue announcement cards and system alerts. Its user id is intentionally omitted from `allowed_bot_ids`, so its posts never trigger an agent turn.
- **Per-provider bots** (`claude`, `codex`, optionally `antigravity`) are the user-facing identities humans @-mention in agent channels. A user message in a channel mapped to one of these bots starts a turn for that provider.

### Channel sessions
Claude Code and Codex use the official Agent Client Protocol (ACP) by default. Threads inherit their parent channel’s choice. Use `/tuimode on` for a terminal on a supported host, `/tuimode off` for ACP, or `/tuimode` to check the current mode. Saved choices survive a restart. Bound terminals and live sessions keep their mode until they end.

To default to terminals, set `providers.claude.runtime` and `providers.codex.runtime` to `tui` and restart the server. To use the ACP default after an upgrade, remove those keys and any unwanted `runtime: tui` overrides in `agents[].channels`. Keep the session host configuration. See [channel modes](docs/discord-session-lifecycle.md#starting-a-conversation).

- **New managed TUI channels** — [Onboarding](docs/onboarding.md) selects the only responding engine. When both hc and rex are available, it lists hc first and asks you to choose. Threads inherit their parent channel’s selection unless assigned separately.
- **Session permissions** — Interrupts and operator termination are available by default, subject to authorization checks. Set `runtime.session_cancel_enabled` to `false` to disable interrupts or `runtime.session_terminate_enabled` to `false` to disable termination and automatic expiry.
- **Terminal input in Discord** — Supported TUI paths relay input typed in the terminal and its output to the bound channel. [#8128](https://github.com/itismyfield/AgentDesk/issues/8128) tracks the remaining differences between hosts.
- **Output relay** — The `tui_o` relay (`src/services/tui_o/`) writes session output to the channel. Its optional `tui_o:` config section covers writer channels, tool cards, turn mode, and an alert channel.
- **After a `dcserver` restart** — AgentDesk can reattach to a surviving session only when the recorded endpoint, session binding and process identity match. Where the provider supports resume, a new CLI process can continue the conversation using its saved provider session ID.
- **Antigravity** — `agy` channels run through a recorded ACP relay (`src/services/agy_acp/`) on Unix. `agy_acp.enabled` turns it on and is off by default; without it a channel turn is refused before it starts.

### Routines
Routines are JavaScript files that register with `agentdesk.routines.register({...})` and run in an embedded QuickJS runtime. Each `tick(ctx)` decides whether to skip, finish, or queue one prompt for ordinary Discord intake.

- **Triggers** — Schedules, check executables (`metadata.check`), and token webhooks (`metadata.hook`). See [conditional routine triggers](docs/routines/conditional-triggers.md).
- **Storage** — Routines need PostgreSQL and are disabled until `routines.enabled: true`.
- **Operation** — `/api/routines/*` covers attach, pause, resume, run-now, and run history. The dashboard has a Routines page.

### Campaigns
A campaign is a durable ledger of work nodes and dependency edges, stored as one atomic revision in PostgreSQL. It lets multi-step work continue after a clear, a compaction, a quota stop, a provider switch, or a server restart. See the [campaign ledger](docs/campaign-ledger.md).

- `/api/campaigns` reads and writes the ledger and its history.

### Decision Requests
An agent can ask a person to choose. `agentdesk decision ask` (or `POST /api/decisions`) posts a forum card and sends the recipient a DM. Use `"recipient":{"dm_only":"owner"}` to send only a DM. A choice in Discord or the dashboard updates the other cards and reaches the requesting session once. See the [decision guide](docs/decision-forum.design.md).

### Multinode Runtime
AgentDesk can run multiple release instances against one PostgreSQL control plane. Each node advertises identity, labels, and capabilities, while PostgreSQL leases prevent duplicate cluster-wide side effects.

- **Hub and runners** — The hub coordinates shared work and can also execute agents. Runners execute assigned work. Each device keeps a stable `cluster.instance_id`, and `/api/cluster/nodes` reports its current role. The dashboard displays **Hub / Runner** for `hub / runner` and the separate feature modes **Full features / Execution only** for `full / runner`. See the [terminology and configuration guide](docs/operations/node-terminology.md).
- **Agent roster ownership** — In cluster mode, exactly one node should be configured as `cluster.role: hub`; that configured hub owns the destructive config-to-DB agent roster sync. All-`auto` clusters can elect a runtime hub, but startup roster sync is intentionally disabled on `auto` nodes so agent edits can appear frozen.
- **Preferred execution device** — Select a device for an agent's new Discord sessions, or use the default policy. Existing sessions keep their owner. A single installation with clustering disabled is displayed as **This computer · Standalone**.
- **Requirement-aware routing** — Work is routed by comparing required labels and [execution requirements](docs/operations/execution-requirements.md) against what each node advertises.
- **Leases and claims** — PostgreSQL leases and claims keep two nodes from processing the same work item or holding the Discord gateway at the same time.
- **Two-node smoke** — The physical MacBook + Mac mini smoke plan lives in `docs/agent-maintenance/multinode-two-node-smoke.md`.

### Memory, MCP, and GitHub
- **Memory** — `memory.backend` selects file-based memory or a Memento MCP server (`auto`, `file`, or `memento`). `/api/memory/recall` and `/remember` expose it over HTTP.
- **MCP servers** — The top-level `mcp_servers:` registry is the runtime MCP catalog; `agentdesk config sync-mcp` syncs it to provider MCP settings.
- **GitHub** — Repositories listed under `github.repos` are synced through the `gh` CLI. The API can create issues.

### Web Dashboard
A React dashboard served from the same binary. Its pages are Home, Agents, Projects, Routines, Stats, Audit, Settings, and Release notes, plus the onboarding wizard.

## Direction

AgentDesk is planned in the open: goals and decisions are recorded in this repository's GitHub issues (most are written in Korean). This section summarizes them as of December 2026. The linked issues are the source of truth.

### 1. Less Code, Same Features
- **Staged reduction** — Product Rust code is being cut from roughly 870k lines (early December 2026) through gates at 550k, 420k, and 350k lines ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705), [#9307](https://github.com/itismyfield/AgentDesk/issues/9307)). Deletions come first, then redesign.
- **Removing a feature is a separate decision** — Shrinking code while keeping behavior and dropping a feature are tracked apart. Dropping a feature needs an explicit owner decision. No new code goes into a path that is scheduled for deletion.
- **Kept for good** — Antigravity (`agy`), multinode, mirroring terminal direct input, Windows, `/model`, and TUI mode ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)).
- **Retired** — The kanban card flow, the old dispatch and auto-queue, review automation, the QuickJS policy engine with its `policies/` files, the Gemini, Grok, OpenCode, and Qwen providers, and the Kakao calendar integration ([#8705](https://github.com/itismyfield/AgentDesk/issues/8705), [#8466](https://github.com/itismyfield/AgentDesk/issues/8466)). Leftovers that are still in the tree, such as the `kanban:` config section, go with the remaining deletion bundles.

### 2. Session Hosts
- **Terminal selection** — Claude and Codex use hc and rex through a shared session interface ([#7583](https://github.com/itismyfield/AgentDesk/issues/7583)).
- **State from hooks, not from the screen** — Busy, stopped, and idle are judged from provider hooks and transcripts instead of reading the terminal screen ([#8081](https://github.com/itismyfield/AgentDesk/issues/8081)).
- **Antigravity over ACP** — `agy` channels move to `agy acp` so they survive restarts ([#8339](https://github.com/itismyfield/AgentDesk/issues/8339)).
- **Structured streams later** — Driving Claude and Codex over structured streams may be added as another host implementation. It is not rushed, and interactive TUI mode stays ([#8834](https://github.com/itismyfield/AgentDesk/issues/8834)).

### 3. One Path for Each Job
- **Input and output** — One inbox, one owner per channel, and one way to start a turn; one delivery ledger and one publisher per channel ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)). The old `turn_bridge` and inflight path is deleted ([#7651](https://github.com/itismyfield/AgentDesk/issues/7651)).
- **Routines** — Shrink to "a condition plus one channel input" ([#8216](https://github.com/itismyfield/AgentDesk/issues/8216)), finish without a person stepping in ([#8965](https://github.com/itismyfield/AgentDesk/issues/8965)), and run on a chosen node ([#8966](https://github.com/itismyfield/AgentDesk/issues/8966)).
- **Campaigns** — A single campaign engine: the server records node state and grants launches, and the rules live in scripts ([#7438](https://github.com/itismyfield/AgentDesk/issues/7438)).
- **CLI and Discord surface** — CLI commands become clients of the HTTP API ([#8981](https://github.com/itismyfield/AgentDesk/issues/8981)). Discord DMs support decision controls and device pairing.
- **State boundary** — Metadata, history, and configuration live in PostgreSQL. The per-turn hot path, local recovery, terminal direct input, and node liveness stay on the node ([#9307](https://github.com/itismyfield/AgentDesk/issues/9307)).

### 4. Code an Agent Can Change Safely
- **Predictable reach** — The architecture goal is that, before changing one place, an AI agent can tell what it has to read and which behavior will change ([#9283](https://github.com/itismyfield/AgentDesk/issues/9283)).
- **Ratchets, not a rewrite** — Four counts may not grow: tables written by more than one area, functions that take the shared `SharedData` state, locked global statics, and the size of the largest dependency cycle. New engine code goes into new crates that own their tables and carry no Discord types ([#9283](https://github.com/itismyfield/AgentDesk/issues/9283), [#9295](https://github.com/itismyfield/AgentDesk/issues/9295)).
- **Accepted by observed behavior** — Changes are judged from outside: end-to-end runs against a fake Discord in PR CI, live end-to-end runs, and nightly transcript replay ([#8324](https://github.com/itismyfield/AgentDesk/issues/8324), [#8120](https://github.com/itismyfield/AgentDesk/issues/8120)).

### 5. Open Goals
These are open issues, not commitments: turn progress that shows up in Discord promptly ([#8964](https://github.com/itismyfield/AgentDesk/issues/8964)), failures that never stall silently ([#8962](https://github.com/itismyfield/AgentDesk/issues/8962)), built-in secretary behavior ([#8540](https://github.com/itismyfield/AgentDesk/issues/8540)), a hand-off to your phone when an agent is stuck ([#9014](https://github.com/itismyfield/AgentDesk/issues/9014)), two-way integration with external agent services ([#9227](https://github.com/itismyfield/AgentDesk/issues/9227)), and prompts that can be edited outside the code ([#8967](https://github.com/itismyfield/AgentDesk/issues/8967)).

## Configuration

### agentdesk.yaml

Start with [`agentdesk.example.yaml`](agentdesk.example.yaml), the canonical schema-synced example. The default file is `~/.adk/release/config/agentdesk.yaml`; use `AGENTDESK_CONFIG` to select another file. Fill in the sections your node uses and configure credentials through onboarding or in the protected local file.

- `decision_gate` configures the decision API and its deadline.
- `session_hosts.herdr_core` and `session_hosts.rex` hold endpoints and channel assignments. Set `default_endpoint` in one section for unassigned channels.
- `tui_o` configures transcript output selection, turn policy, and tool cards. The boot-time `agy_acp.enabled` switch is off in the example.
- Enable `routines` after configuring PostgreSQL. Use `mcp_servers` for connector settings and `memory` for file or Memento selection.
- `cluster` is off by default. Members share PostgreSQL and use distinct, stable `instance_id` values. See [node terminology](docs/operations/node-terminology.md), [runner setup](docs/operations/worker-runtime-profile.md), and [preferred execution devices](docs/operations/agent-execution-node.md).

For example, a hub can use:

```yaml
cluster:
  enabled: true
  instance_id: example-main-node
  role: hub
  runtime_profile: full
```

Use an agent's **Preferred execution device** for new sessions. When adding a runner, set `cluster.nodes.<runner-id>.trusted_forward_origin` to its approved HTTPS origin on **every computer that can become the gateway** (`runtime_profile: full`), including standbys. A runner's advertisement alone does not establish trust.

See [configuration reload classes](docs/config-reload-classes.md) to tell which edits apply immediately and which need a restart.

The old `policies:` and `review:` sections and `kanban.manager_channel_id` belonged to the retired policy engine and card flow. The example's empty `kanban:` map is for the historical relay alert threshold and does not enable card management.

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
<!-- Generated from the key table in src/services/settings/resolve; regenerate: ADK_WRITE_SETTINGS_PRECEDENCE_DOC=1 cargo nextest run --lib services::settings::resolve:: -->

Rust readers resolve these keys with `settings::resolve`: the persisted value when it outranks YAML, else the node's YAML snapshot, else the default. An unreadable kv layer falls through to YAML and the default.

| Persisted value | YAML field | Default | Persisted value outranks YAML when |
|---|---|---|---|
| `runtime-config` field `dispatchRateLimitGateEnabled` | `runtime.dispatch_rate_limit_gate_enabled` | `true` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `dispatchRateLimitGateDangerPct` | `runtime.dispatch_rate_limit_gate_danger_pct` | `100` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `rateLimitStaleSec` | `runtime.rate_limit_stale_sec` | `600` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `kv_meta` row `context_compact_percent_codex` | `runtime.context_compact_percent_codex` | `100` | it parses as a non-negative integer |
<!-- END GENERATED: runtime setting precedence -->

Only a single node (`cluster.enabled: false`) or the `cluster.role: hub` node seeds YAML into `kv_meta` at boot. Runner and auto nodes read the hub's seeded values and fail startup until the hub has initialized `server_port` and `runtime-config`; see the ADR's seeding ownership section.

The native clear switches were retired (#7266); old YAML keys are ignored.
Discord `/clear` and `!clear` use the same general session-reset path.

For example, `onboarding.provider_suffix_map: {"-ai": antigravity, "-cc": codex, "-ag": null}` adds `-ai`, changes `-cc` to Codex, and removes `-ag`; other registry suffixes remain available. Keys are normalized to lowercase with a leading `-`; channel names still match exactly, and the longest matching suffix wins. Unknown providers and overlapping suffixes produce warnings; invalid provider entries are ignored, preserving any registry entry at that key. Unknown keys under `onboarding` are ignored. `onboarding.default_provider` sets the provider fallback when there is no explicit provider or matching suffix; an invalid value warns and uses the registry default.

Onboarding completion uses `onboarding.guild_id`, then `discord.guild_id`, when the request omits its guild. This preserves an existing runtime `discord.guild_id`; initial setup with no runtime guild saves the selected guild. An explicit request guild wins and updates the runtime guild. Each completion channel can set `category` to a label from `onboarding.default_categories` or a raw Discord category ID; newly created channels receive that `parent_id`, and name-based reuse requires the same category. Existing channels supplied by ID are not moved. Unknown labels or invalid category IDs are rejected before creation. Changing the selected category also changes completion retry identity.

Dashboard picker aliases remain separate from backend routing. Legacy tmux session names without an explicit provider prefix keep their historical registry provider regardless of `default_provider` changes.

### Environment Variables

See the [environment variable reference](docs/generated/env-reference.md) for the full list. Common variables are listed below.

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

An Agent action queues one command-bot input to the primary channel (`execution_mode: "channel"`) or a new public thread for the run (`"thread"` or omitted). Success means the input was queued, not that a provider ran or replied. For limits, checkpoints, and migration details, see the [routine runtime guide](docs/routines/runtime-reliability.md).

Check windows, once-per-window runs, and token webhooks are described in [conditional routine triggers](docs/routines/conditional-triggers.md).

## CLI Reference

The [CLI reference](docs/generated/cli-reference.md) lists subcommands, flags and positional arguments.
`agentdesk --help` and `agentdesk <command> --help` show public commands and their arguments
at runtime.

Frequently used entry points:

```
agentdesk dcserver                               # Start Discord control plane
agentdesk onboarding                             # Inspect setup and required fields
agentdesk doctor [--fix] [--profile quick|deep|security]
agentdesk dashboard                              # Open the dashboard or print its URL over SSH
agentdesk send --target channel:<ID> --content <TEXT>
agentdesk decision ask --json-file <FILE>        # Store a decision request
agentdesk api GET /api/health                    # Call any API endpoint
scripts/deploy-release.sh                        # Approved release workflow
```

`agentdesk send` posts to `/api/discord/send` on the local Full server. Use
the configured loopback port or set `AGENTDESK_API_URL` to a loopback origin
without a path, query or fragment. The default source is `system` and the default
bot is `command`. Each invocation gets a new delivery ID. To retry a
specific operation, supply the same `--delivery-id <ID>` on the first attempt
and every retry with the same payload. While the server process retains its
receipts, retries skip confirmed chunks. Check delivery after a lost response
or server restart. The CLI never resends automatically. For outage alerts use
`discord-sendmessage`. For file attachments use `discord-sendfile`.

`agentdesk send-to-agent` posts to `/api/agents/{id}/message` on the same
server. Pass `--expect-reply true` to request a reply or `--expect-reply false` to skip it.
Add `--start-turn` to assign new work through `/api/agents/{id}/handoff`.
The server tracks the work on a single card in the requesting channel or thread.
With `--expect-reply true`, it also wakes the requesting session with the task summary,
worker and result. With `--expect-reply false`, only the card updates.
Both modes honor `--channel-kind` and `--no-prefix`.

To stop a session, use the dashboard or the authenticated `POST /api/sessions/{key}/force-kill` operation. Confirm the target first: the server enforces host-specific termination policy and may stop a verified terminal execution.

If the server is unreachable, `send` and `send-to-agent` print one error line to
stderr and exit with status 1. None falls back to direct database or Discord access.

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

Use `/api/docs` on a running Full server or `agentdesk guide api` offline. The [generated route inventory](docs/generated/route-inventory.md) maps routes to their implementation. Key groups:

| Group | Endpoints | Description |
|-------|-----------|-------------|
| `/api/agents` | CRUD + turns, skills, timeline | Agent management |
| `/api/sessions`, `/api/dispatched-sessions` | List, output, force-kill, resume-previous, cleanup | Agent runtime sessions |
| `/api/channels`, `/api/turns` | Queued inputs, clear, watcher state, turn cancel | Per-channel turn control |
| `/api/routines` | Attach, pause, resume, run-now, runs, webhooks | Routines |
| `/api/campaigns` | Work ledger, history, node updates and deploy-check evidence | Campaigns |
| `/api/decisions` | Ask, read | Decision requests |
| `/api/cluster` | Nodes | Multinode coordination |
| `/api/settings` | Company + config/runtime subroutes | Platform configuration surfaces |
| `/api/github` | Repo sync, issue create | GitHub integration |
| `/api/discord` | `/send`, `/send-to-agent`, channel messages, bindings. Legacy top-level `/api/send*` aliases were removed. | Discord access layer |
| `/api/memory` | Recall, remember, forget | Agent memory |
| `/api/health` | Public safe health summary | Service status |
| `/api/health/detail` | Authenticated/local detailed diagnostics | Provider/runtime diagnostics |
| `/api/onboarding` | Status, validate, complete | Setup wizard backend |
| `/api/docs` | Endpoint discovery + category drill-down | Self-documenting API |
| `/ws` | WebSocket | Live dashboard updates |

Full API documentation is grouped by category. The public health summary exposes only safe status; detailed diagnostics and administrative routes use configured access controls. See the [API trust boundary](docs/operational-api-trust-boundary.md).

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
│  │ Database │   │ TUI: hc, rex              │                    │
│  │(Postgres)│   │ Headless: provider CLI    │                    │
│  └──────────┘   └──────┬────────────────────┘                    │
└────────────────────────┼─────────────────────────────────────────┘
                         │
          Provider CLIs: Claude Code · Codex · Antigravity
```

The dashboard is a static React build served by the Full server. Execution-only runners do not serve the Full dashboard or gateway. Provider logins, workspaces, and transcripts stay on the execution node. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for modules and layers and the [worker inventory](docs/generated/worker-inventory.md) for registered workers.

### Design Principles
1. **Single Binary** — One Rust binary; PostgreSQL is the only required external runtime dependency
2. **Single Process Per Node** — Each node is one `agentdesk dcserver` process; multinode coordination is persisted in PostgreSQL rather than a sidecar coordinator
3. **Single Database Control Plane** — PostgreSQL holds the shared state (agents, sessions, routines, campaigns, decision requests, kv_meta, worker nodes). The old SQLite-only test feature was retired after the #868 / #1239 / #3035 cutovers.
4. **Sessions Outside the Server** — A managed TUI runs in its host, so restarting `dcserver` need not end the pane. Non-interactive CLI turns do not have this reattachment guarantee.
5. **Self-Contained** — No Node.js, Python, or other runtimes needed at deploy time
6. **No Policy VM** — Product behavior is Rust; the only embedded scripting is the routine runtime

## Limitations

- **Service setup** — The macOS installer registers launchd. Linux and Windows users can register a service through `agentdesk onboarding` or run `dcserver` in the foreground.
- **Node-local provider execution** — Agents run on registered AgentDesk nodes. Each node still needs its own authenticated provider CLIs and local MCP/tooling for the capabilities it advertises.
- **Discord-dependent** — Agent communication requires Discord. There is no built-in alternative messaging backend.
- **Recovery is tied to the original host** — A session name alone cannot identify a live terminal session. If the host or its process has been replaced, restarting `dcserver` does not bring that pane back.
- **Leftovers from retired features** — Some configuration keys, tables, and documents still mention kanban, dispatch, or policies until the remaining deletion bundles land. [`FEATURES.md`](FEATURES.md) describes the supported product surface.
- **Single PostgreSQL control plane** — Multiple AgentDesk nodes can share one PostgreSQL instance. Multi-PostgreSQL HA, sharding, and split-brain recovery are outside the current design.
- **Provider CLI required** — AI providers (Claude Code, Codex, Antigravity) must be installed and authenticated on the host machine for agents to function.
- **GitHub integration via CLI** — GitHub features require the `gh` CLI tool to be installed and authenticated.

## Project Structure

```
AgentDesk/
├── src/                        # Rust source
│   ├── main.rs                 # Entry point + CLI dispatch
│   ├── config.rs               # YAML configuration
│   ├── cli/                    # CLI commands (dcserver, onboarding, client)
│   ├── db/                     # PostgreSQL schema helpers, migrations, typed queries
│   ├── domain/                 # Provider catalog and shared domain types
│   ├── github/                 # Issue sync
│   ├── server/                 # Axum HTTP server + WebSocket
│   │   └── routes/             # HTTP route handlers (list: docs/generated/route-inventory.md)
│   └── services/               # Provider integrations + platform abstractions
│       ├── discord/            # Serenity/Poise gateway, router, recovery
│       ├── session_host/       # Session host abstraction (hc, rex)
│       ├── tui_o/              # Session output relay
│       ├── routines/           # Routine loader and runtime
│       ├── decision_gate/      # Decision requests
│       ├── cluster/            # Multinode coordination
│       └── turn_orchestrator.rs # Turn lifecycle management
├── crates/                     # Workspace crates (adk-base, adk-chat, adk-engine, adk-runtime, adk-store, …)
├── dashboard/                  # React + TypeScript dashboard
├── docs/                       # ADRs and design documents
└── scripts/                    # Install, build, deploy, verify scripts
```

## Acknowledgments

AgentDesk incorporates and builds upon code from the following projects:

- **[cokacdir](https://github.com/kstost/cokacdir)** (MIT License) — A Rust-based Telegram relay for Claude Code sessions. AgentDesk was originally forked from cokacdir's Telegram relay foundation, then extended with Discord support, session management, tmux lifecycle, and turn bridge functionality.

## License

AgentDesk is licensed under the [MIT License](LICENSE).

You are free to use, modify, and distribute this software, including for commercial purposes. Under the MIT License, redistributions must retain the applicable copyright and permission notices. See [NOTICE](NOTICE) for upstream and other third-party attributions.

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details.
