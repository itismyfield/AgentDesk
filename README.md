# AgentDesk

> AI agent orchestration platform — a single Rust binary that manages teams of AI agents through Discord, with a web dashboard, kanban pipeline, and hot-reloadable policy engine.

AgentDesk lets you run multiple AI agents (Claude Code, Codex, or any CLI-based provider) as a coordinated team. Agents communicate through Discord, execute tasks via tmux sessions, and follow configurable workflows defined in JavaScript policy files.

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

When tmux is unavailable, provider turns automatically fall back to `ProcessBackend` instead of tmux sessions. That path still posts ADK session heartbeats every 30 seconds, but live child processes cannot be reattached after a `dcserver` restart. After restart, AgentDesk starts a fresh backend process on the next turn and only restores provider-native session IDs when the underlying CLI supports resume.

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
| **`announce`** | Authoritative trigger source: posts dispatch envelopes (`DISPATCH:<uuid>`), PM cards, and agent-to-agent routing via `/api/discord/send`. Other agent bots treat its messages as turn triggers. | Administrator (simplest) or Send Messages + Manage Messages + Manage Channels + Manage Roles |
| **`notify`** | Informational notifications only — issue announcement cards (`📋 새 이슈 #N`, `✅ #N 완료`), system alerts. Its user id is intentionally NOT in `allowed_bot_ids`, so its messages do not trigger agent turns (#1448 follow-up). | Send Messages, Read Message History |
| **Per-provider** (`claude`, `codex`, …) | User-facing bots humans @-mention in agent channels. When a user posts in a channel mapped to one of these bots, AgentDesk runs a turn for that provider. Add one bot per provider you plan to use. | Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads (the wizard's generated invite includes all of these — required for dispatch threads) |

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

### Kanban Pipeline
Cards flow through a configurable pipeline with automated transitions:

```
backlog → ready → requested → in_progress → review → done
                                    ↓            ↓
                              pending_decision  blocked
```

- **Pipeline-driven transitions** — States, gates, and hooks are defined in YAML pipeline configs
- **Dispatch-driven lifecycle** — Cards advance via task dispatches, not manual status changes
- **Counter-model review** — Claude reviews Codex's work and vice versa, with configurable max rounds
- **Auto-queue with batch phases** — Automatic card progression with priority scoring, dependency-aware phased execution, and phase gate verification
- **GitHub sync** — Bidirectional issue synchronization with DoD checklist mirroring
- **Escalation alerts** — Cards that need a person are sent as a Discord DM to `discord.owner_id`
- **Audit logging** — Every state transition and dispatch event is recorded

### Policy Engine
Business logic lives in JavaScript files under `policies/`, hot-reloaded without restarting:

| Policy | Purpose |
|--------|---------|
| `00-escalation.js` | Manual-intervention alerts: dedupe, re-alert cooldown, escalation flush loop |
| `00-pr-tracking.js` | Card→PR linkage cache and PR sync helpers |
| `kanban-rules.js` | Core lifecycle: dispatch completion → review entry |
| `review-automation.js` | Counter-model review dispatch, verdict processing, review state sync |
| `auto-queue.js` | Batch-phased card queuing, phase gate dispatch, slot management |
| `ci-recovery.js` | CI failure detection, auto-rerun, and recovery card creation |
| `timeouts.js` (+ `timeouts/` modules) | Stale card detection, deadlock recovery, idle session kill, branch guard, dispatch maintenance |
| `triage-rules.js` | GitHub issue auto-classification and agent assignment |
| `pipeline.js` | Multi-stage workflow progression |

No policy merges pull requests. Every merge goes through a PR that an agent babysits: it confirms CI and review, then merges, and repairs the PR on failure.

Repository policy files under `policies/` are canonical for shipped behavior. Release copies under `~/.adk/release/policies/` are deployment replicas, and operator-local policy directories are extensions selected by `policies.dir`. For the complete policy/config source map, see [`docs/source-of-truth.md`](docs/source-of-truth.md).

**Upgrade note (PM Decision Gate removal).** Completed work now enters review directly, and nothing advances a card still parked in the old `awaiting_dod` review sub-state. Before and after upgrading, check for leftovers:

```sql
SELECT id, title FROM kanban_cards WHERE status = 'review' AND review_status = 'awaiting_dod';
```

Recover each one with `POST /api/kanban-cards/{id}/rereview` (body `{"reason": "awaiting_dod cleanup"}`, plus the `Authorization: Bearer` / `X-Channel-Id` headers when `server.auth_token` / `kanban.manager_channel_id` are set). It clears the sub-state and starts a fresh counter-model review; `/resume` rejects this sub-state.

### Policy Tests
Local policy development now has a dedicated Node runner for the repository copies under `policies/`.

Run the full suite:

```bash
npm run test:policies
```

What the harness does:
- Loads each policy file in a Node VM without booting the Rust server
- Injects a mocked `agentdesk` bridge so hooks can execute side-effect paths
- Lets tests assert dispatch creation, status transitions, review state sync, and SQL-driven branches

Where to add tests:
- `policies/__tests__/kanban-rules.test.js`
- `policies/__tests__/auto-queue.test.js`
- `policies/__tests__/review-automation.test.js`
- `policies/__tests__/timeouts.test.js`
- Shared helpers live in `policies/__tests__/support/harness.js`

Test-writing rules:
- Prefer hook-level coverage first (`onCardTransition`, `onDispatchCompleted`, `onReviewEnter`)
- Mock only the SQL and bridge calls the scenario actually needs
- Keep assertions on observable side effects: `agentdesk.dispatch.create`, `agentdesk.kanban.setStatus`, `agentdesk.kanban.setReviewStatus`, `agentdesk.reviewState.sync`
- Export only Node-safe test surfaces from policy files via guarded `module.exports` blocks so QuickJS runtime behavior stays unchanged

### Tiered Tick System
Policies hook into a 3-tier periodic tick system running on a dedicated OS thread:

| Hook | Interval | Typical Use |
|------|----------|-------------|
| `onTick30s` | 30s | Retry recovery, notification delivery, deadlock detection |
| `onTick1min` | 1m | Stale card timeouts, auto-queue walk, CI recovery |
| `onTick5min` | 5m | Idle session cleanup, merge queue processing, reconciliation |
| `onTick` | 5m (legacy) | Backward compatibility for older policies |

### Multi-Bot Architecture
Each bot identity has a distinct role so message intent stays unambiguous:

- **`announce`** is the authoritative trigger source. It posts dispatch envelopes (`── implementation dispatch ──\nDISPATCH:<uuid>…`), PM cards, and agent-to-agent messages routed through `/api/discord/send`. Other agent bots accept its messages as turn triggers when its user id is listed under `auth.allowed_bot_ids`.
- **`notify`** delivers informational notifications — issue announcement cards (`📋 새 이슈 #N`, `✅ #N 완료`) and system alerts. Its user id is intentionally omitted from `allowed_bot_ids`, so its posts never trigger an agent turn (the routing change landed in #1448 follow-up).
- **Per-provider bots** (`claude`, `codex`, optionally `antigravity`) are the user-facing identities humans @-mention in agent channels. A user message in a channel mapped to one of these bots starts a turn for that provider. Each agent can be wired to multiple provider bots — see `agents[].channels` in `agentdesk.yaml` — letting Claude and Codex (or any combination) work side-by-side on the same agent role.

### Web Dashboard
A React-based dashboard served from the same binary:

- **Kanban Board** — Drag-and-drop card management with column filters
- **Agent Manager** — Agent configuration, skills, timeline, sessions, kanban tab
- **Analytics** — Activity heatmaps, audit logs
- **Settings** — Runtime configuration, onboarding re-run, policy management

### Turn Orchestration
Agent turn lifecycle is managed by a dedicated orchestration layer (`src/services/turn_orchestrator.rs`, extracted from the Discord adapter):
- **Heartbeat monitoring** — Tracks agent session liveness
- **Completion guard** — Validates dispatch results before card transitions
- **Deadlock detection** — Identifies stuck sessions and auto-recovers with configurable thresholds; the stall watchdog and THREAD-GUARD stale-check landed in #1446
- **Watcher lifecycle** — Tmux watcher shutdown rules live in `src/services/discord/watchers/lifecycle.rs`, split out of `tmux.rs` in #1435
- **Reaction cleanup** — Mixed ⏳/❌ dispatch reactions are normalized by the cleanup pass added in #1445
- **Inflight tracking** — Per-provider inflight files for concurrent session management

### Multinode Runtime
AgentDesk can run multiple release instances against one PostgreSQL control plane. Each node advertises identity, labels, provider capabilities, and node-local MCP health through `worker_nodes`, while PostgreSQL leases prevent duplicate cluster-wide side effects.

- **Hub and runners** — The hub coordinates shared work and can also execute agents. Runners execute assigned work. Each device keeps a stable `cluster.instance_id`, and `/api/cluster/nodes` reports its current role. The dashboard displays **Hub / Runner** for `hub / runner` and the separate feature modes **Full features / Execution only** for `full / runner`. See the [terminology and configuration guide](docs/operations/node-terminology.md).
- **Agent roster ownership** — In cluster mode, exactly one node should be configured as `cluster.role: hub`; that configured hub owns the destructive config-to-DB agent roster sync. All-`auto` clusters can elect a runtime hub, but startup roster sync is intentionally disabled on `auto` nodes so agent edits can appear frozen.
- **Preferred execution device** — Select a device for an agent's new Discord sessions, or use the default policy. Existing sessions keep their owner. A single installation with clustering disabled is displayed as **This computer · Standalone**.
- **Capability-aware routing** — Dispatch claims compare required labels/providers/MCP health against registered runner capabilities and record routing diagnostics when a node is ineligible.
- **Lease-backed work claims** — `task_dispatches` and dispatch outbox rows use PG claim owner, expiry, and idempotency fields so multiple nodes do not process the same work item concurrently.
- **Exclusive resource locks** — `/api/cluster/resource-locks*` serializes node-local resources such as Unreal Editor, MCP endpoints, and project-level test execution.
- **Issue-as-spec phase evidence** — `issue_specs` and `test_phase_runs` connect GitHub issue acceptance criteria to deterministic phase runs, and `/api/cluster/test-phase-runs/evidence` returns the latest passing evidence for a phase and PR head SHA. No policy gates merges on it.
- **Regression coverage** — `.github/workflows/ci-nightly.yml` runs the `multinode_regression` job; the physical MacBook + Mac mini smoke plan lives in `docs/agent-maintenance/multinode-two-node-smoke.md`.

## Configuration

### agentdesk.yaml

The main configuration file at `~/.adk/release/config/agentdesk.yaml`:

```yaml
server:
  port: 8791              # HTTP server port
  host: "0.0.0.0"         # Bind address
  auth_token: "secret"    # Optional API authentication token

discord:
  bots:
    announce:                       # Authoritative trigger bot — DISPATCH cards, PM cards, /api/discord/send
      token: "your-announce-bot-token"
      description: Announce
      agent: announce
    notify:                         # Informational bot — issue/completion cards (#1448 follow-up)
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
  dm_default_agent: family-counsel  # optional: route DMs without a binding to this agent

# Optional top-level MCP server registry (used by Memento and other MCP-aware agents)
mcp_servers:
  memento:
    url: http://127.0.0.1:57332/mcp
    auth:
      type: bearer
      token_env_var: MEMENTO_ACCESS_KEY
review_mcp_allowlist: [memento, github] # optional: extra MCP servers exposed to review/review-decision dispatches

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
# dispatch claims, and resource locks.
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
    opt_out_dispatch_types: ["create-pr", "github-sync"]
    constraints: [noop]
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

policies:
  dir: "./policies"
  hot_reload: true

# Live-tunable kanban runtime knobs. Most timeout values live under `runtime:` (see
# `RuntimeSettingsConfig`) and can be hot-edited from the dashboard runtime panel.
kanban:
  manager_channel_id: "channel-id"  # optional: PM/manager Discord channel

review:
  enabled: true
  max_rounds: 3
```

For canonical edit paths across runtime config, prompts, policies, memory, `CLAUDE.md`, and MCP mirrors, see [`docs/source-of-truth.md`](docs/source-of-truth.md). Legacy config snapshots (`*.pre-*`, `*.bak`, `*.migrated`) are archival only and belong under `~/.adk/release/config/.backups/YYYY-MM-DD/`; use `scripts/archive-config-backups.sh` instead of leaving them beside canonical files.

Authenticated session forwarding uses the configured node origin only after exact advertised-origin, capability, lease freshness, URL, and DNS-address validation. Connections are pinned to the validated DNS answers, preserve hostname-based TLS SNI, ignore environment proxies, and do not follow redirects. HTTPS is required by default. Cleartext HTTP is rejected unless the node enables both `allow_private_forwarding` and the independent `allow_insecure_http_forwarding`; even then every answer must be RFC1918, IPv6 ULA, or Tailscale CGNAT, so public, mixed, loopback, link-local, metadata, multicast, and unspecified targets remain blocked. Deprecated IPv6 site-local (`fec0::/10`) targets are blocked on both HTTP and HTTPS, regardless of either opt-in. The second flag explicitly acknowledges that the shared bearer is visible on the private network and is intended only for constrained development deployments; it is not implied by private-address consent. Roll out without an availability gap in this order: configure `cluster.nodes.<instance>.trusted_forward_origin` on every node (and private-address/cleartext opt-ins only where strictly required), then upgrade runners until they advertise matching origins and forwarding capabilities, and upgrade the gateway/hub last. Existing configurations remain loadable because both opt-ins default to false; a pre-existing HTTP origin starts returning a typed 503 until it is migrated to HTTPS or explicitly restricted to private HTTP with both flags. During the mixed-version interval, a missing trust entry intentionally returns a typed 503 instead of falling back to discovery. Draft PR #4916 must integrate `resume-candidates` through the shared `forward_resume_candidates` helper and receiver fence rather than restoring raw URL concatenation or independent authorization-header logic.

### Runtime Configuration

AgentDesk keeps settings in multiple surfaces on purpose. The contract is per-surface canonical owner plus explicit precedence and restart semantics, not a single physical store. The full decision record lives in [`docs/adr-settings-precedence.md`](docs/adr-settings-precedence.md).

| Surface | Canonical owner | Storage / precedence | Persistence and restart semantics | API |
|---------|------------------|----------------------|-----------------------------------|-----|
| Company settings | General settings UI / callers that own the merged JSON | `kv_meta['settings']` only. No YAML baseline. | Persists until replaced. `PUT /api/settings` is full replace, so callers must merge hidden keys before saving. Retired legacy keys are stripped server-side. | `GET/PUT /api/settings` |
| Runtime config | Dashboard live-runtime controls | Hardcoded defaults < `agentdesk.yaml` `runtime:` < `kv_meta['runtime-config']` override JSON | Applies immediately. Explicit overrides (`__runtimeConfigExplicitKeys`) survive restart ahead of YAML; non-explicit saved values rebase onto YAML/defaults. `runtime.reset_overrides_on_restart=true` resets the whole surface to baseline. | `GET/PUT /api/settings/runtime-config` |
| Policy/config keys | Dashboard policy controls and automation helpers | Hardcoded defaults < YAML sections (`review:`, `runtime:`, `kanban:`) < individual `kv_meta` rows | `PATCH` writes live overrides. YAML-backed keys are re-seeded on restart, while hardcoded-only keys keep their DB override unless the reset flag is on. `server_port` is surfaced as read-only config metadata. | `GET/PATCH /api/settings/config` |
| Onboarding/secrets | Dedicated onboarding wizard | Dedicated onboarding keys and flows | Tokens and setup secrets stay outside the general settings form. | `/api/onboarding/*` |
| Channel provider rules | `onboarding.provider_suffix_map` / `default_provider` | Registry defaults, then YAML entries: add a key, replace its provider, or set its value to `null` to remove that suffix. An empty section preserves registry behavior. | Applied from the server config snapshot (including successful hot reload). Explicit provider selections win. | Channel dispatch and onboarding |

<!-- BEGIN GENERATED: runtime setting precedence -->
<!-- Generated from the key table in src/services/settings/resolve; regenerate: ADK_WRITE_SETTINGS_PRECEDENCE_DOC=1 cargo test --lib services::settings::resolve:: -->

Rust readers and policy `agentdesk.config.get` resolve these keys with `settings::resolve`: the persisted value when it outranks YAML, else the node's YAML snapshot, else the default. An unreadable kv layer falls through to YAML and the default.

| Persisted value | YAML field | Default | Persisted value outranks YAML when |
|---|---|---|---|
| `runtime-config` field `dispatchRateLimitGateEnabled` | `runtime.dispatch_rate_limit_gate_enabled` | `true` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `dispatchRateLimitGateDangerPct` | `runtime.dispatch_rate_limit_gate_danger_pct` | `100` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `rateLimitStaleSec` | `runtime.rate_limit_stale_sec` | `600` | it is listed in `__runtimeConfigExplicitKeys` or differs from the default |
| `runtime-config` field `maxEntryRetries` | `runtime.max_entry_retries` | `3` | it has the expected JSON type |
| `kv_meta` row `requested_timeout_min` | `runtime.requested_timeout_min` | `45` | it parses as a non-negative integer; every layer is raised to at least 1 |
| `kv_meta` row `in_progress_stale_min` | `runtime.in_progress_stale_min` | `120` | it parses as a non-negative integer; every layer is raised to at least 1 |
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

### Writing Custom Policies

Create a `.js` file in the `policies/` directory. It will be automatically loaded and hot-reloaded:

```javascript
var myPolicy = {
  name: "my-custom-policy",
  priority: 50,  // Lower = runs first (range: 1-999)

  onSessionStatusChange: function(payload) {
    // payload: { agentId, status, dispatchId, sessionKey }
    agentdesk.log.info("Agent " + payload.agentId + " is now " + payload.status);
  },

  onCardTransition: function(payload) {
    // payload: { card_id, from, to, status }
  },

  onCardTerminal: function(payload) {
    // payload: { card_id, status }
  },

  onDispatchCompleted: function(payload) {
    // payload: { dispatch_id, kanban_card_id, result }
  },

  onReviewEnter: function(payload) {
    // payload: { card_id, from }
  },

  onReviewVerdict: function(payload) {
    // payload: { card_id, dispatch_id, verdict, notes, feedback }
  },

  // Tiered ticks — choose the interval that fits your use case
  onTick30s: function() { /* fast: retries, notifications */ },
  onTick1min: function() { /* normal: timeouts, queue walk */ },
  onTick5min: function() { /* slow: reconciliation, cleanup */ }
};

agentdesk.registerPolicy(myPolicy);
```

### Bridge API (available in policy JS)

The QuickJS engine installs the `agentdesk.*` global with ~21 namespaces (sources in `src/engine/ops/`). The most commonly used surface:

```javascript
// Database (Postgres-backed; use ? placeholders, sqlx rebinds them)
agentdesk.db.query("SELECT * FROM agents WHERE id = ?", ["my-agent"])

// Key-value store (TTL-aware; replaces direct kv_meta writes for ephemeral state)
agentdesk.kv.set("pr:42", JSON.stringify(meta), 3600)   // ttlSeconds optional
agentdesk.kv.get("pr:42")                                // null if missing or expired
agentdesk.kv.delete("pr:42")

// Cards (typed queries with filters)
agentdesk.cards.list({ status: "ready", unassigned: true })
agentdesk.cards.get(cardId)
agentdesk.cards.assign(cardId, agentId)
agentdesk.cards.setPriority(cardId, "high")

// Kanban state transitions (fires hooks automatically)
agentdesk.kanban.setStatus(cardId, "in_progress")
agentdesk.kanban.setStatus(cardId, "done", true)        // force
agentdesk.kanban.getCard(cardId)
agentdesk.kanban.reopen(cardId, "ready")
agentdesk.kanban.setReviewStatus(cardId, "rework_pending", { suggestion_pending_at: null })

// Review state
agentdesk.reviewState.sync(cardId, "idle")
// Create-PR lifecycle helpers (#743 redesign)
agentdesk.reviewAutomation.handoffCreatePr(cardId, { /* dispatch payload */ })
agentdesk.reviewAutomation.recordPrCreateFailure(cardId, "gh exit 128", stampGen)
agentdesk.reviewAutomation.reseedPrTracking(cardId)

// Dispatch
agentdesk.dispatch.create(cardId, agentId, "implementation", "Task title")
agentdesk.dispatch.markFailed(dispatchId, "Stale dispatch auto-failed after 24h")

// Pipeline
agentdesk.pipeline.resolveForCard(cardId)
agentdesk.pipeline.getConfig()
agentdesk.pipeline.kickoffState(config)
agentdesk.pipeline.nextGatedTarget(currentStatus, config)
agentdesk.pipeline.isTerminal(status, config)
agentdesk.pipeline.terminalState(config)

// Auto-queue + phase gate
agentdesk.autoQueue.activate("run-123")                   // or activate({ run_id, repo, agent_id, ... })
agentdesk.autoQueue.updateEntryStatus(entryId, "active", "policy")
agentdesk.autoQueue.pauseRun(runId, "manual-hold")
agentdesk.autoQueue.resumeRun(runId, "policy-resume")
agentdesk.autoQueue.completeRun(runId, "policy", { reason: "all entries done" })
agentdesk.autoQueue.savePhaseGateState(runId, phase, state)
agentdesk.queue.status()                                  // run/slot snapshot used by dashboards

// Agents
agentdesk.agents.get(agentId)

// Configuration (live runtime keys + yaml-backed config)
agentdesk.config.get("review_max_rounds")

// Messaging — third arg picks the bot:
//   "announce" → trigger-bearing card (DISPATCH, PM)
//   "notify"   → informational only (does NOT trigger an agent turn, post-#1448)
agentdesk.message.queue("channel:123456", "Hello", "announce", "system")
agentdesk.message.queue("channel:123456", "📋 새 이슈 #42", "notify", "issue-sync")

// HTTP — loopback only, used to call the local AgentDesk API from policy JS
agentdesk.http.post(
  "http://127.0.0.1:8791/api/sessions/" + sessionKey + "/force-kill",
  { retry: false, reason: "idle 30분 초과 — 자동 정리" }
)

// External commands (allow-list: gh, git)
agentdesk.exec("gh", ["issue", "close", "42", "--repo", "owner/repo"])
agentdesk.exec("git", ["-C", repoDir, "log", "--oneline", "-5"])

// Session control
agentdesk.session.sendCommand(sessionKey, "/compact")
agentdesk.session.kill(sessionKey)

// Inflight turn tracking
agentdesk.inflight.list()
agentdesk.inflight.remove(provider, channelId)

// Quality / friction reporting
agentdesk.quality.emit({
  event_type: "api_friction",
  card_id: cardId,
  payload: { note: "duplicate dispatch on retry" }
})

// Runtime helpers (signals, retrospectives, inventory refresh)
agentdesk.runtime.emitSignal("escalation_routed", { card_id })
agentdesk.runtime.recordCardRetrospective(cardId, "done")
agentdesk.runtime.refreshInventoryDocs(worktreePath)

// CI recovery primitives
agentdesk.ciRecovery.setBlockedReason(cardId, "ci_failure:lint")
agentdesk.ciRecovery.getCardStatus(cardId)
agentdesk.ciRecovery.getReworkCardInfo(cardId)
agentdesk.ciRecovery.listWaitingForCi()

// DM reply hooks (used by escalation/triage flows)
agentdesk.dmReply.register(sourceAgent, userId, context, ttlSeconds)
agentdesk.dmReply.pending(userId)
agentdesk.dmReply.consume(userId)

// Logging
agentdesk.log.info("message")
agentdesk.log.warn("message")
agentdesk.log.error("message")
```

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
agentdesk query [queue|dispatches|phase-gate]    # Queue + dispatch + phase-gate snapshot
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

AgentDesk exposes 270 REST API endpoints. Key groups:

| Group | Endpoints | Description |
|-------|-----------|-------------|
| `/api/agents` | CRUD + signal, skills, timeline | Agent management |
| `/api/kanban-cards` | CRUD + assign, `/transition`, `/retry`, `/redispatch`, `/rereview`, `/reopen`, batch actions | Work item management. `/transition`, `/retry`, `/redispatch`, and `/queue/generate` are **single-call complete** — do not chain them (#1442). Response fields differ per endpoint: `/retry` and `/redispatch` return `new_dispatch_id` + `next_action`; `/transition` returns `cancelled_dispatch_ids`, `created_dispatch_id`, and `next_action_hint` (and requires `force=true` when an active dispatch exists, #1444); `/queue/generate` returns `run`, `entries`, and the `skipped_due_to_active_dispatch` / `skipped_due_to_dependency` / `skipped_due_to_filter` arrays. |
| `/api/dispatches` | CRUD + cancel | Task assignment tracking |
| `/api/queue` | Generate, dispatch-next, reorder, status, slots | Batch-phased work queuing |
| `/api/sessions` | List, update, cleanup | Agent runtime sessions |
| `/api/pipeline` | Stages, config, graphs, card history | Pipeline configuration |
| `/api/settings` | Company + config/runtime subroutes | Platform configuration surfaces |
| `/api/github` | Repo sync, dashboard views, issue actions | GitHub integration |
| `/api/discord` | `/send`, `/send-to-agent`, `/send-dm`, channel messages, bindings, DM reply hooks. Legacy top-level `/api/send*` aliases were removed. | Discord access layer |
| `/api/cluster` | Nodes, routing diagnostics, resource locks, task-dispatch claims, issue specs, phase evidence | Multinode coordination |
| `/api/health` | Public safe health summary | Service status |
| `/api/health/detail` | Authenticated/local detailed diagnostics | Provider/runtime diagnostics |
| `/api/onboarding` | Status, validate, complete | Setup wizard backend |
| `/api/docs` | Endpoint discovery + category drill-down + decision-tree guides such as `/api/docs/card-lifecycle-ops` (#1443) | Self-documenting API |

Full API documentation is available at `/api/docs` when the server is running, with category-based grouping and parameter details.

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│                   AgentDesk Binary (Rust)                │
│                                                         │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌────────┐  │
│  │ Discord  │  │   Turn   │  │   HTTP   │  │ GitHub │  │
│  │ Gateway  │  │Orchestr. │  │ Server   │  │  Sync  │  │
│  │(serenity)│  │  (tmux)  │  │  (axum)  │  │  (gh)  │  │
│  └────┬─────┘  └────┬─────┘  └────┬─────┘  └───┬────┘  │
│       │              │             │             │       │
│  ┌────┴──────────────┴─────────────┴─────────────┴────┐  │
│  │           Supervised Worker Registry                 │  │
│  └────┬──────────────┬─────────────┬─────────────┬────┘  │
│       │              │             │             │       │
│  ┌────┴─────┐  ┌─────┴────┐  ┌────┴─────┐  ┌───┴────┐  │
│  │ Dispatch │  │  Policy   │  │ Database │  │   WS   │  │
│  │ Service  │  │  Engine   │  │(Postgres)│  │Broadcast│  │
│  │ +outbox  │  │(QuickJS)  │  │          │  │        │  │
│  └──────────┘  └──────────┘  └──────────┘  └────────┘  │
│                     │                                    │
│              ┌──────┴──────┐                             │
│              │  policies/  │  ← JS files (hot-reload)    │
│              │  *.js       │                             │
│              └─────────────┘                             │
└─────────────────────────────────────────────────────────┘
         │
    ┌────┴────┐
    │ React   │  ← Dashboard (static build)
    │Dashboard│
    └─────────┘
```

### Design Principles
1. **Single Binary** — One Rust binary; PostgreSQL is the only required external runtime dependency
2. **Single Process Per Node** — Each node is one `agentdesk dcserver` process; multinode coordination is persisted in PostgreSQL rather than a sidecar coordinator
3. **Single Database Control Plane** — PostgreSQL holds all live state (agents, cards, dispatches, sessions, kv_meta, worker nodes, resource locks, phase evidence). The old SQLite-only test feature was retired after the #868 / #1239 / #3035 cutovers; SQLite compatibility files are migration inputs, not a live runtime backend.
4. **Hot-Reloadable Policies** — Business logic in JS, editable without rebuild
5. **Self-Contained** — No Node.js, Python, or other runtimes needed at deploy time
6. **Pipeline-Driven** — State machines defined in YAML, not hardcoded in Rust or JS

## Limitations

- **Installer is macOS-focused** — The `curl | bash` installer and launchd integration target macOS. Linux systemd and Windows service support exist through `agentdesk init`, but native runtime setup is still a manual path.
- **Node-local provider execution** — Agents run on registered AgentDesk nodes. Each node still needs its own authenticated provider CLIs and local MCP/tooling for the capabilities it advertises.
- **Discord-dependent** — Agent communication requires Discord. There is no built-in alternative messaging backend.
- **tmux optional** — Agent sessions use tmux by default, but a backend process mode is available that does not require tmux. That fallback keeps heartbeats, not tmux-style watcher reattachment after restart.
- **Single PostgreSQL control plane** — Multiple AgentDesk nodes can share one PostgreSQL instance. Multi-PostgreSQL HA, sharding, and split-brain recovery are outside the current design.
- **Provider CLI required** — AI providers (Claude Code, Codex) must be installed and authenticated on the host machine for agents to function.
- **GitHub integration via CLI** — GitHub features require the `gh` CLI tool to be installed and authenticated.

## Project Structure

```
AgentDesk/
├── src/                        # Rust source
│   ├── main.rs                 # Entry point + CLI dispatch
│   ├── config.rs               # YAML configuration
│   ├── kanban/                 # Kanban state machine + transition hooks
│   ├── pipeline.rs             # Pipeline config resolution
│   ├── cli/                    # CLI commands (dcserver, init, client)
│   ├── db/                     # PostgreSQL schema helpers, migrations, typed queries
│   ├── dispatch/               # Dispatch creation, outbox, delivery
│   ├── engine/                 # QuickJS policy engine + bridge ops
│   │   └── ops/                # Bridge namespaces (cards, kanban, dispatch, kv, http, runtime, quality, ...)
│   ├── github/                 # Issue sync, auto-triage
│   ├── server/                 # Axum HTTP server + WebSocket
│   │   └── routes/             # HTTP route handlers (list: docs/generated/route-inventory.md)
│   └── services/               # Provider integrations + platform abstractions
│       ├── discord/            # Serenity/Poise gateway, router, recovery
│       │   └── watchers/lifecycle.rs   # Tmux watcher lifecycle (extracted from tmux.rs in #1435)
│       ├── dispatches/         # Dispatch service layer
│       ├── turn_orchestrator.rs # Turn lifecycle management
│       ├── issue_announcements.rs # Notify-bot routing for issue cards (#1448 follow-up)
│       ├── retrospectives.rs   # Terminal card retrospectives
│       └── api_friction/       # API friction reporting
├── policies/                   # JavaScript policy files (repo canonical; release mirror hot-reload)
├── dashboard/                  # React 19 + TypeScript + Vite + Tailwind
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
