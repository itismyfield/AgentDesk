# CLAUDE.md Load Hierarchy

Claude Code loads multiple `CLAUDE.md` files when it launches inside an agent workspace. This document pins down which files exist, which ones actually affect AgentDesk agents, and which order wins when the same rule shows up in more than one place.

Pair it with [`source-of-truth.md`](source-of-truth.md), which owns the canonical write paths for each file below.

## Layers (highest merge priority last)

Claude Code concatenates matching `CLAUDE.md` content into its instruction stream. Later layers do not overwrite earlier ones — they append, so the last file to speak on a topic effectively wins for the model. The ordering below reflects how Claude Code traverses the filesystem from global to workspace.

1. **Global user** — `~/.claude/CLAUDE.md`
   - Optional operator symlink into Obsidian, for example `~/ObsidianVault/RemoteVault/10_Claude/<host>/claude-home/CLAUDE.md`.
   - Loaded on every Claude Code session regardless of working directory.
   - Scope: personal Claude Code add-ons (Subagent Strategy, Sidecar, RTK include, etc.).
   - Edit: the symlink target. Do not replace the symlink with inline content.

2. **Repo root** — `<repo>/CLAUDE.md` (absent in AgentDesk)
   - Claude Code would load it when its cwd is a repo root, but the AgentDesk repo tracks no `CLAUDE.md` or `AGENTS.md` (`scripts/ci/checks.d/0241-repo-agent-contract-files-must-stay-out-of-git.sh` fails if Git tracks either file). This layer is empty for the AgentDesk repo and its campaign worktrees.
   - AgentDesk agent instructions live in the Obsidian prompts instead: the shared prompt `~/ObsidianVault/RemoteVault/adk-config/agents/_shared.prompt.md` and the per-agent prompts beside it. Operational path mappings live in [`docs/source-of-truth.md`](source-of-truth.md).
   - Edit: those Obsidian files. Do not add a repo-root `CLAUDE.md`.

3. **Downstream workspace** — e.g. `~/CookingHeart/CLAUDE.md`
   - Only applies when Claude Code is launched from that workspace (i.e. not from the AgentDesk repo). Each workspace owns its own contract.
   - Edit: the file in the target workspace repo directly.

### Agent-specific layer (optional)

A workspace-local `CLAUDE.md` applies when it actually exists in the working directory hierarchy. AgentDesk has no loader for the archived per-agent CLAUDE/MEMORY directories in `config/memories/archive/`; they are not active instruction layers.

## ADK-affecting layers

For an agent running under AgentDesk the layers that actually affect behavior are, in order:

- Layer 1 (`~/.claude/CLAUDE.md`) — always.
- Layer 2 (`<repo>/CLAUDE.md`) — none for the AgentDesk repo itself (campaign worktrees, release promotions), which carries no such file. For agents working on CookingHeart or similar downstream repos, layer 2 is the workspace CLAUDE.md of that repo instead.
- The AgentDesk shared prompt and per-agent prompt — always, through prompt composition rather than CLAUDE.md loading.

Layer 3 is out of AgentDesk's scope — it belongs to the downstream workspace's own contract.

## Deduplication rule

If the same instruction appears in more than one layer, keep it in the most-specific layer that needs it and remove it from the broader layers. Concretely:

- Agent-identity content (role name, responsibilities, tool preferences) belongs in the per-agent prompt (canonical Obsidian `~/ObsidianVault/RemoteVault/adk-config/agents/<role>.prompt.md`, mirrored into `~/.adk/release/config/agents/<role>.prompt.md` by deploy) — not in any `CLAUDE.md`.
- Project-specific instructions live in the target workspace repository’s own `CLAUDE.md`.
- AgentDesk-wide agent rules live in the Obsidian shared prompt (`~/ObsidianVault/RemoteVault/adk-config/agents/_shared.prompt.md`), not in a repo `CLAUDE.md`.
- Personal Claude Code preferences live in layer 1 (`~/.claude/CLAUDE.md`).

When removing a duplicate, leave a one-line commit note pointing at the surviving canonical location rather than an inline comment in the file.

## Related

- [`source-of-truth.md`](source-of-truth.md) — canonical edit paths for all config, prompt, and memory surfaces, including the global and downstream workspace CLAUDE.md files.
- `scripts/archive-config-backups.sh` — archives legacy config snapshots (`*.pre-*`, `*.bak`, `*.migrated`) into `~/.adk/release/config/.backups/YYYY-MM-DD/`. Run during config cleanup; never leave snapshots beside canonical files.
