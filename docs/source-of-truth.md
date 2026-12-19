# Source Of Truth

This document answers one question: when the same knowledge appears in repo files, runtime files, provider config, or legacy backups, which file do we edit?

The rules below are derived from the current runtime/layout code in `src/runtime_layout/paths.rs`, `src/services/discord_config_audit.rs`, `src/services/mcp_config.rs`, and the release copy flow in `scripts/deploy-release.sh`.

The runtime and operator paths in this index were verified on 2026-04-24 with `ls`, `find`, `plutil`, and targeted `rg` checks. If a path is absent on another host, recreate it through the documented init/deploy/repair workflow instead of inventing a second canonical location.

The orchestration rule-surface rows (lane caps, campaign execution rules) were added on 2026-09-11. Paths were checked with `ls`, and every registered pointer was verified by locating the rule body and its enclosing heading in the canonical file — grepping a heading string only proves the heading exists, not that the rule lives under it. Mirror content was not verified and is not assumed to match the canonical file; runtime-managed caches are recorded as downstream consumer surfaces, not as replicas you may edit or quote.

## Rules

- Edit the canonical path only. Replicas and fallback files are read-only unless a migration or restore workflow explicitly says otherwise.
- Repo-tracked files are edited in this repo and then promoted into `~/.adk/release/`.
- Operator-managed runtime files under `~/.adk/release/config/` are edited in place. They are not currently git-tracked, so audit uses `agentdesk config audit`, targeted diffs, and structured backups instead of `git log`.
- Per-agent prompt files are NOT tracked in this repo (operator-private content). An explicitly configured `AGENTDESK_OBSIDIAN_AGENTS_SRC` can be mirrored into `~/.adk/release/config/agents/` by `scripts/deploy-release.sh`.
- Legacy snapshots (`*.pre-*`, `*.bak`, `*.migrated`) are archive-only. They belong under `~/.adk/release/config/.backups/YYYY-MM-DD/`, not next to canonical files.
- Compatibility seams such as `bot_settings.json` and `_shared.md` aliases are not canonical write targets.
- Older docs with deprecated front matter are retained for history. Their config and policy lists are not write targets unless they point back here.
- Merges into `main` always go through a pull request that an agent babysits: it confirms CI and review, then merges, and repairs the PR on failure. No policy merges automatically.
- `main` branch protection requires a pull request and the required status checks. `enforce_admins` is off (decided 2026-12-19): an administrator merge is allowed only for a PR whose files are all Markdown outside `prompts/` and `skills/`, and for a PR whose only failed jobs lost their runner and passed on another run of the same input. Every other PR merges after its required checks pass, and no one pushes directly to `main`.
- Branch protection is the enforcement mechanism for these merge rules. `.githooks/pre-push` enforces inventory-doc freshness (it exits 1 when inventory generation fails or generated docs drift without `GIT_AUTO_REGEN_DOCS=1`), but it does not reject a push because its destination is `main`.

## Matrix

| Vector | Canonical file | Allowed replicas / consumers | Edit path | Audit command |
| --- | --- | --- | --- | --- |
| User-visible feature contracts and coverage | Repo [handwritten feature rows](user-feature-map.rows.yaml) and [scenario YAMLs](../tests/e2e/tui_relay/scenarios/README.md) | [Feature map](user-feature-map.md) and the [coverage JSON artifact](e2e/multi-provider-e2e.md#user-feature-coverage-metadata) describe supported specifications. Actual run evidence stays in E2E reports. | Edit rows or scenario metadata. Landing regenerates the Markdown with `python3 scripts/generate_user_feature_map.py --write --base-ref origin/main`. | `python3 scripts/generate_user_feature_map.py --validate --base-ref origin/main` |
| Campaign ledger and dependency DAG | Canonical PostgreSQL `campaigns` and `campaign_revisions`, via [campaign API](campaign-ledger.md). | AgentDashboard reads the same API; browser selection and temporary briefs are not authoritative copies. | GET then PUT with expected_revision. Reuse the same campaign ID after clear, compaction or quota interruption. Do not keep a second ledger in tmp or Obsidian. | GET /api/campaigns/{id} and /history; compare revision, stages, rounds, owner/session, evidence and next actions. |
| Runtime root layout | `~/.adk/release/` | Managed subtrees include `config/`, `skills/`, `bin/agentdesk`, and `data/`. | Change the root through `AGENTDESK_ROOT_DIR`, `agentdesk init`, or deploy flow. Do not scatter runtime files into the repo. | `ls -la ~/.adk/release ~/.adk/release/config` |
| Runtime baseline config | `~/.adk/release/config/agentdesk.yaml` | `$AGENTDESK_CONFIG` explicitly selects another file. `agentdesk.example.yaml` documents shape, not live state. Runtime overrides in `kv_meta['runtime-config']` are a separate live-override surface. | Edit `~/.adk/release/config/agentdesk.yaml`. | `./target/debug/agentdesk config audit --dry-run` |
| Discord bot bindings, agent roster, channel map | `~/.adk/release/config/agentdesk.yaml` (`discord:` and `agents[].channels`) | Optional `~/.adk/release/config/org.yaml` supplies fallback definitions; YAML wins. Legacy bot settings and DB materialization retain their existing migration contracts. `role_map.json` is ignored. | Edit `~/.adk/release/config/agentdesk.yaml` only. | `./target/debug/agentdesk config audit --dry-run` |
| Operational database routing and state | `~/.adk/release/config/agentdesk.yaml` (`database:` and `data:`) selects the database. Current verified config names Postgres `127.0.0.1:5432/agentdesk`. | DB rows can mirror `agentdesk.yaml` agent/channel data during migration. File-canonical prompts, policies, MCP config, and memory paths must not be edited by changing DB rows. | Edit DB routing in `agentdesk.yaml`; edit operational records through AgentDesk APIs or dedicated migrations, not docs cleanup. | `rg -n "^(data\|database):" ~/.adk/release/config/agentdesk.yaml` |
| macOS release LaunchAgent | `~/Library/LaunchAgents/com.agentdesk.release.plist` | Generated by `agentdesk emit-launchd-plist` from `src/cli/init.rs`. `scripts/install.sh` and `scripts/deploy-release.sh` install/reload it. Env overlay: `~/.adk/release/config/launchd.env`. The generated plist sets the soft `NumberOfFiles` resource limit, clamped to the host hard limit, so tmux/provider sessions do not inherit launchd's low default soft limit without lowering the hard limit. | Edit `~/.adk/release/config/launchd.env` for operator env values. Persistent plist shape changes belong in the generator, under a code-scoped issue. | `plutil -lint ~/Library/LaunchAgents/com.agentdesk.release.plist && /usr/libexec/PlistBuddy -c 'Print :SoftResourceLimits:NumberOfFiles' ~/Library/LaunchAgents/com.agentdesk.release.plist` |
| Optional operator connectors | Connector env/config such as `AGENTDESK_OBSIDIAN_AGENTS_SRC` and `AGENTDESK_OBSIDIAN_SKILL_ROOT` | Doctor (`agentdesk doctor --json`) and dashboard settings (`GET /api/settings/operator-connectors`) read the same connector status model. Missing optional connectors are `skipped` or `invalid`, not core startup failures. | Edit the connector-specific env/config value. Do not add a global operator profile for P0 portability. | `agentdesk doctor --json --profile quick` and `curl -sf http://127.0.0.1:8791/api/settings/operator-connectors` |
| Per-agent prompt files | The operator’s explicitly configured `AGENTDESK_OBSIDIAN_AGENTS_SRC` or local `prompt_file` | When configured, deploy mirrors the directory into `~/.adk/release/config/agents/`. An unset source leaves the existing mirror unchanged. Archive copies are not edit targets. | Edit the configured canonical file, then redeploy to mirror it. API path inspection still runs at deploy staging. | Inspect the configured source and its mirror. |
| Shared prompt | The configured `shared_prompt` | The release tree may carry `config/agents/_shared.prompt.md` and existing symlink aliases. An unset optional source does not remove or replace them. | Edit the configured canonical file, not an alias. | Compare the configured source and the existing mirror. |
| Workspace agent contract (`CookingHeart/AGENTS.md`) | `~/CookingHeart/AGENTS.md` | None. This lives in the target workspace repo, not in AgentDesk. | Edit the workspace repo file directly. | `git -C ~/CookingHeart log -- AGENTS.md` |
| Global operator guidance | `~/ObsidianVault/RemoteVault/10_클라이언트/AGENTS.md` | `~/AGENTS.md` and `~/.codex/AGENTS.md` are symlinks to it on mac-mini and mac-book; `~/.claude/CLAUDE.md` is not used (removed 2026-10-27). Behavioral rules live in Memento anchors; this file only bootstraps them. | Edit the Obsidian file. Do not replace the symlinks with ad hoc content. | `readlink ~/AGENTS.md ~/.codex/AGENTS.md` |
| Claude Code shared hooks (`ask-user-guard`, `read-guard`, `rtk-json-safe-rewrite`, `sleep-guard`, `tmp-search-guard`) | Obsidian `~/ObsidianVault/RemoteVault/adk-config/claude-hooks/` | `~/.claude/hooks/<name>` on mac-book and mac-mini are symlinks to it. Settings run `rtk-json-safe-rewrite` through `/bin/bash` because sync does not carry the exec bit. | Edit the Obsidian file. Do not replace the symlinks with local copies. | `ls -l ~/.claude/hooks` |
| Campaign coordinator tools and main watch scripts | Private GitHub repo `itismyfield/adk-ops`, branches `coord-tools` and `main-watch` | Working copies `~/.adk/release/lane-runs/hl-20260925/coord-tools` (pushed after every commit by `githooks/post-commit`) and `.../main-watch` (pushed hourly). | Commit in the working copy; the push follows. | `git -C <working copy> ls-remote origin` |
| AgentDesk repo agent guidance | None in the repo. The repo tracks no `CLAUDE.md` or `AGENTS.md`; agent instructions live in the Obsidian shared prompt and per-agent prompts (rows above). | Operational source mapping lives in this document. | Edit the Obsidian prompt files for agent instructions; edit this file for operational source mapping. Do not add a repo-root `CLAUDE.md`. | `git ls-files CLAUDE.md AGENTS.md` prints nothing |
| Workspace CLAUDE guide | `~/CookingHeart/CLAUDE.md` | Workspace-local copies or exports may exist elsewhere, but this file is the workspace contract. | Edit the workspace repo file directly. | `git -C ~/CookingHeart log -- CLAUDE.md` |
| Shared agent knowledge | `~/.adk/release/config/memories/shared-agent-knowledge/shared_knowledge.md` | Provider prompts and context builders consume it only when Memento MCP is unavailable (`memory.shared_knowledge_injection`, default `auto`); it is not mirrored back into repo history. | Edit the runtime file or the managed memory workflow that owns it. Do not store turn history here. | `sed -n '1,80p' ~/.adk/release/config/memories/shared-agent-knowledge/shared_knowledge.md` |
| Shared agent memory (SAM) | `~/.adk/release/config/memories/shared-agent-memory/<agent>.json` | Runtime readers and memory sync tooling consume these JSON files. | Prefer tool-driven updates; manual edits are repair-only. | `ls ~/.adk/release/config/memories/shared-agent-memory/<agent>.json` |
| Long-term memory (LTM) | `~/.adk/release/config/memories/long-term/<agent>/` | Historical Obsidian long-term paths are legacy inputs; current managed path is under `config/memories/long-term/`. | Edit through the memory workflow or the canonical runtime files under this tree. | `find ~/.adk/release/config/memories/long-term/<agent> -maxdepth 2 -type f \| sort` |
| MCP server declarations | `~/.adk/release/config/agentdesk.yaml` (`mcp_servers:`) | Codex mirror: `~/.codex/config.toml` via `sync_codex_mcp_servers()`. Claude consumer: `~/.claude/.mcp.json`. Provider config is a consumer surface, not the source. | Edit `~/.adk/release/config/agentdesk.yaml`, then restart or resync. Do not hand-edit provider mirrors unless repairing a broken sync. | `rg -n "mcp\|mcp_servers" ~/.adk/release/config/agentdesk.yaml ~/.codex/config.toml ~/.claude/.mcp.json` |
| Skill manifest | Repo `skills/manifest.json` for repo-owned packages; the separate operator skill catalog manifest for other packages | `$AGENTDESK_ROOT_DIR/skills/manifest.json` is the repo manifest mirror. `src/runtime_layout/skill_sync.rs` links repo packages globally when `global` is true (or the name is in `global_core_skills` and `global` is unset), and under each workspace named in `workspaces`. The `providers` list controls the link format: `claude` → `.claude/commands/<name>.md`, `codex` → `.codex/skills/<name>`, `antigravity` → `.agents/skills/<name>`. An empty provider list selects those three. | Edit the manifest that owns the package. Redeploy to refresh the repo manifest mirror. | Inspect `skills/manifest.json` and the provider symlink targets. |
| Per-skill packages | [`skills/<skill>/`](../skills/manifest.json) for the operations skills in the repo manifest; the operator skill catalog for other skills | Deploy refreshes `$AGENTDESK_ROOT_DIR/skills/`. On startup, `migrate_legacy_skill_links` can re-copy external packages into that runtime directory, including older packages with the same name. The external catalog uses its own `targets`: `claude` links `SKILL.md` into `.claude/commands/`, `codex` links the package into `.codex/skills/`, and `claude-skill` links the package into `.claude/skills/`. | Edit the canonical package only. At cutover, point the old catalog package at the repo source before resyncing or deploying. Keep snapshots outside the package directory so sync cannot copy them. | Check the package source, its manifest entry, and the provider symlink targets. |
| Operator routine scripts | Operator-private `routines/**/*.js` under the release runtime root (default `~/.adk/release/routines/`). Git ignores this tree in the checkout; public repo history must not gain personal routine scripts. | The routine loader captures script metadata from the configured `routines.dir` plus optional `routines.additional_dirs`; `POST /api/routines/<id>/resume` validates metadata/checkpoint contracts before enabling a migrated routine. Release staging overlays only Git-tracked routine paths and keeps the runtime directory in place when the checkout has none. Cluster deploy copies missing scripts to the peer and preserves existing peer files. Only `.js` files whose code calls `agentdesk.routines.register(` (optionally `globalThis.`-prefixed; comments, strings, template text and regex literals do not count) are QuickJS routine entries, in `routines.dir` and every `routines.additional_dirs` override root alike; any other `.js` (Node helpers, shared libraries) is never evaluated or reported as unregistered. Exception: a script that is already loaded keeps its last-known-good registration after its register call is removed, and the loader logs a failure on each re-evaluation its failure backoff allows until the file is removed. To retire a routine, pause its row, then remove the `.js` from every routine root (or move it outside them). Remove the script from each peer runtime too, since the next cluster deploy can copy a peer’s remaining copy back. | Edit the operator-private runtime routine file on each node that runs it. Do not commit routine JS to GitHub; repo changes should be limited to runtime engine code, API contracts, docs, or non-personal examples outside `routines/`. | `git ls-files routines` must be empty; `find ~/.adk/release/routines -maxdepth 2 -type f` lists runtime scripts on a default installation |
| `API_FRICTION:` marker contract | Repo [`docs/source-of-truth.md`](source-of-truth.md) and `/api/docs/api-friction-markers` | Runtime extraction/persistence lives in `src/services/discord/turn_bridge/` and `src/services/api_friction/`; events/rollups live in Postgres tables `api_friction_events` and `api_friction_issues`; Memento is an optional consumer. | Edit this document first when changing marker schema or operator contract; edit `src/services/api_friction/` only for runtime parser/storage behavior. Do not add ad hoc grep/cron collectors unless replacing the built-in collector under a dedicated migration. | `rg -n "API_FRICTION\|api_friction" docs src/services src/server/routes/docs.rs` |
| Lane-admission resource judgment (CPU idle, memory free %, memory pressure level, swapout rate, disk free) | Repo `scripts/lane_headroom.sh` — the thresholds AND the measurement method are the script, not prose. | Orchestrators call it before starting a lane and read only stdout line 1 (`HEADROOM: OK` / `HEADROOM: NO <reasons>`) and rc (0/1). Prompt/skill text (Obsidian `_shared.prompt.md` ★ section, `99_Skills/agentdesk-issue-pipeline/SKILL.md`) may reference the path but must not restate the numbers — frozen system prompts and compacted skill bodies are why the prose copy failed twice (#5438). `tests/test_lane_headroom_5438.sh` pins the output contract and the boundary values. The `scripts/_defaults.sh` deploy pre-flight (#4255) is a separate, deploy-scoped gate that fails OPEN; it is not a second authority for lane admission. | Edit `scripts/lane_headroom.sh` (thresholds live in its `LANE_HEADROOM_*` defaults, rationale in its header comment) and update the test in the same change. Do not copy thresholds into prompts, skills, or docs. | `bash scripts/lane_headroom.sh; echo "rc=$?"` and `bash tests/test_lane_headroom_5438.sh` |
| Orchestration models, quotas, WIP and review policy | Obsidian `99_Skills/agentdesk-issue-pipeline/SKILL.md` and its linked `references/availability-and-budget.md`. | Shared/project prompts point to the skill; they do not duplicate limits. Memento anchors are historical context, not a replacement for current policy. Provider symlinks and release skill caches are consumers. | Edit the skill source; refresh runtime consumers through their existing sync/deploy flow. | Inspect the canonical skill and its references; do not compare obsolete numeric copies. |
| Campaign execution and evidence rules | Obsidian `99_Skills/agentdesk-issue-pipeline/SKILL.md` and linked completion/execution references. | `project-agentdesk.prompt.md` points to the source. Runtime skill packages are derived consumers. | Edit the skill source; preserve live work and refresh consumers at the next safe boundary. | Inspect evidence against the canonical completion and execution rules. |
| LaunchAgent operator env overlay | `~/.adk/release/config/launchd.env` | Loaded by the LaunchAgent generator (`agentdesk emit-launchd-plist`) and by `scripts/install.sh` / `scripts/deploy-release.sh`. Do not duplicate values into the plist directly. | Edit the runtime file. Reload via `launchctl bootout`/`bootstrap` or the deploy script. | `cat ~/.adk/release/config/launchd.env` |
| Memento MCP-backed memory | Memento MCP-managed store on disk (operator-private). Scope contract: [`docs/memory-scope.md`](memory-scope.md) (#1100). | The default audience is private (`workspace=memory_group, agentId=role`); group sharing uses the same workspace and `agentId=default`; global sharing omits workspace and uses `agentId=default`. Missing groups preserve the legacy cwd scope. File-canonical content (prompts, runtime config, policies, skills, memory tiers listed in this matrix) MUST NOT be mirrored into Memento. When unsure, keep the audience private. Claude Code's provider-local auto-memory tree (`~/.claude/projects/<encoded-cwd>/memory/`) is not a Memento mirror and is not an AgentDesk memory surface — agents neither read nor write it. | Use the Memento MCP tool surface (`remember`, `amend`, `forget`, `memory_consolidate`). Avoid file-level edits to the MCP store. Widen the audience only by explicit decision; durability does not imply global visibility. `/api/memory/recall` and `/api/memory/forget` return an explicit unsupported/capability error only when runtime-active Memento is selected; they do not inspect or mutate the MCP-backed store. | `mcp__memento__memory_stats` and `mcp__memento__context` |
| PostgreSQL local memory fallback | PostgreSQL `local_memory` table managed by `migrations/postgres/0074_local_memory.sql` when Memento is unavailable or `ADK_FORCE_LOCAL_MEMORY=1`. | The table stores route-level fallback rows with `workspace` metadata; it does not implement Memento `permanent` scope, promotion, or amend semantics. File-canonical content still MUST NOT be mirrored here. | Use `/api/memory/{recall,remember,forget}` when the response reports `source: "local"` / local `detected_backend`, or direct SQL against `local_memory` for audits and repair. If runtime-active Memento is selected and you intentionally want local fallback rows, set `ADK_FORCE_LOCAL_MEMORY=1` before calling the route. Keep MCP-backed and fallback audit results separate. | `psql "$DATABASE_URL" -c "SELECT id, topic, kind, workspace, created_at FROM local_memory ORDER BY created_at DESC LIMIT 20;"` or `ADK_FORCE_LOCAL_MEMORY=1 curl -sf -X POST http://127.0.0.1:8791/api/memory/recall -H 'Content-Type: application/json' -d '{"limit":20}'` |
| Archived config snapshots | `~/.adk/release/config/.backups/YYYY-MM-DD/` | None. This is the only allowed home for `*.pre-*`, `*.bak`, and `*.migrated` snapshots. | Never edit in place. Restore or diff explicitly if needed. | `find ~/.adk/release/config/.backups -maxdepth 2 -type f \| sort` |

## Per-Vector Detail

The matrix above is the operational lookup. The per-vector notes below capture intent, common mistakes, and the smallest relevant invariant for each knowledge surface.

### Runtime baseline config (`config/agentdesk.yaml`)

The release-managed `agentdesk.yaml` is the entry point for Discord bindings, agent roster, MCP servers, database routing, and pipeline selection. The repository-root `agentdesk.example.yaml` documents the configuration format. The resolver does not discover `~/.adk/release/agentdesk.yaml` automatically. Move any remaining root-level file to `config/agentdesk.yaml` before installing or upgrading. For a manually launched process, `AGENTDESK_CONFIG` still selects the exact file. Remove `session_hosts.claude_guard_channels` and `AGENTDESK_CLAUDE_SUBMIT_GUARD_CHANNEL_IDS`; the Claude submit canary no longer uses either. Run `agentdesk config audit --dry-run` to confirm the live configuration reflects the intended change.

Memory settings use `memory:` in YAML, or `config/memory-backend.json` when YAML has no memory section. The root-level `memory-backend.json` is no longer discovered. In JSON, `sak_path`, `sam_path`, and `ltm_root` belong under `file`.

For a fresh portable operator, `python3 scripts/operator-init-portable.py --root ~/.adk/release` creates the canonical config path, prompt stubs, runtime directories, and `config/launchd.env.example`. It does not write secrets and does not overwrite existing files unless `--force` is supplied.

### Per-agent prompt files (`agents/<role>.prompt.md`)

Per-agent prompts are operator-private. When `AGENTDESK_OBSIDIAN_AGENTS_SRC`
is explicitly set to a valid directory, deploy mirrors the flat
`<role>.prompt.md` files from it. Otherwise it preserves the local mirror.
The shared prompt is still selected by `shared_prompt`; no vault location is
inferred. Optional skill audit roots use `AGENTDESK_OBSIDIAN_SKILL_ROOT`.

### Shared agent rules (`agents/_shared.prompt.md`)

Shared prompt instructions are appended to every per-agent prompt at composition time. Two compatibility symlinks (`config/agents/_shared.md` and `config/_shared.md`) point back at the canonical Obsidian-sourced file via the release mirror; never replace these aliases with copied text or edit the alias path. Pitfall: a missing alias is a deploy-time symptom — recreate the link from the canonical mirror, do not introduce a second canonical file.

The shared prompt also carries the in-prompt "정본 편집 경로 (Canonical Edit Path)" section (#1099) that points every agent back to this matrix and to the WIP commit discipline. When the matrix here changes, update that section in the Obsidian shared prompt as well so that agents see the new canonical path on their next turn.

### WIP commit discipline (`src/utils/wip_detect.rs`)

Uncommitted edits in an agent worktree are a known regression source: a fix that exists only on disk disappears as soon as the next dispatch wipes the worktree, and the cause becomes hard to recover. The runtime helper `check_wip_uncommitted_files()` in `src/utils/wip_detect.rs` reports staged/unstaged/untracked file counts for a given workspace, and the Discord turn-end warning facade (`src/services/discord/turn_end_wip_warning.rs`) emits a best-effort warning before completion surfaces when the active inflight row still points at dirty WIP. The shared prompt section above tells every agent to commit (or explicitly discard) WIP before ending a turn; the helper is the runtime-side check that the prompt rule is being honored. Pitfall: do not silence the warning by committing into the wrong worktree — verify the canonical path matrix first.

### CLAUDE.md hierarchy

Only two CLAUDE.md surfaces exist, and they must not be conflated with each other or with the Obsidian prompts. Global operator guidance is the single Obsidian file `10_클라이언트/AGENTS.md`, linked as `~/AGENTS.md` (Claude Code loads it as an ancestor-directory AGENTS.md) and `~/.codex/AGENTS.md` (Codex global); `~/.claude/CLAUDE.md` is not used. The AgentDesk repo itself carries no `CLAUDE.md`; AgentDesk-specific agent rules live in the Obsidian shared prompt (`~/ObsidianVault/RemoteVault/adk-config/agents/_shared.prompt.md`) and per-agent prompts, and operational mappings live in this document. Each downstream workspace (e.g. `~/CookingHeart/CLAUDE.md`) carries its own contract for that codebase. The archived per-agent CLAUDE/MEMORY directories have no runtime loader. Full load order, priority, and dedup rules are documented in [`docs/claude-md-load-order.md`](claude-md-load-order.md). Pitfall: do not copy content between layers — they have different audiences and different update cadences.

### MCP server declarations

MCP servers are declared once in `agentdesk.yaml` under `mcp_servers:` and fanned out by `sync_codex_mcp_servers()` into `~/.codex/config.toml`. Claude Code reads `~/.claude/.mcp.json`, which is also a derived consumer surface. Pitfall: hand-editing either provider mirror diverges them from the source and the next sync silently overwrites the change; always edit `agentdesk.yaml` and re-run the sync (or restart the daemon).

### Skills

The AgentDesk operations skills in [`skills/manifest.json`](../skills/manifest.json) are maintained with the code in `skills/<skill>/`. Deploy refreshes the runtime skill mirror; the manifest controls which provider links AgentDesk manages. Vault-owned skills outside this list still use the separate `skill-sync` manifest. For a provider target not supported by the repo manifest (for example the Claude `claude-skill` directory target), retain that target via `skill-sync` pointing at the repo package, not an independent copy. Do not edit runtime or provider mirrors directly.

Before committing a repo skill, run `python3 scripts/check-portable-paths.py --skills-only` from the checkout. For names and private aliases that cannot be identified by a generic pattern, keep a local list outside the repo and pass it with `--private-terms`.

### Memory tiers (SAM / SAK / LTM / workspace)

Memento is the single canonical memory store. The file-based SAK/SAM/LTM skills (`memory-read`, `memory-write`, `memory-merge`) were retired 2026-11-09 and are no longer shipped or linked. The SAK file (`shared_knowledge.md`) is kept but injected into prompts only as the fallback for deployments whose agents lack the Memento MCP: `memory.shared_knowledge_injection` defaults to `auto` (inject only when no `memento` server is in `mcp_servers`, including the default one added when `MEMENTO_ACCESS_KEY` is set); `on`/`off` force it. Pitfall: do not reintroduce file-based memory writes or the Obsidian LTM tree as canonical.

### API_FRICTION markers

`API_FRICTION:` is the canonical structured marker for API documentation gaps discovered during agent work. Emit it only when an agent had to infer a contract, trial-and-error an endpoint, or use a workaround because `/api/docs` was missing or misleading. The marker must be one physical line:

```text
API_FRICTION: {"endpoint":"GET /api/agents","friction_type":"missing-docs","summary":"agent docs omitted response fields","workaround":"read source to check the response","suggested_fix":"document status/result response fields in /api/docs/agents/agents","docs_category":"agents"}
```

Required JSON fields are `endpoint`, `friction_type`, and `summary`. Optional fields are `workaround`, `suggested_fix`, `docs_category`, and `keywords`. Accepted aliases are `surface` for `endpoint`, `type` or `frictionType` for `friction_type`, `workaround_method` for `workaround`, `suggestedFix` for `suggested_fix`, and `docsCategory` for `docs_category`.

Runtime collection is already built in: the Discord turn bridge extracts valid marker lines, strips them from the delivered response, persists events to Postgres `api_friction_events`, optionally writes Memento topic `api-friction`, and native maintenance aggregates repeated fingerprints into `api_friction_issues` / GitHub issues. Invalid JSON markers remain visible in the response and are logged as parse errors so the agent can fix the marker.

Pitfall: do not add a parallel grep/cron collector for the same marker unless a dedicated migration replaces the runtime collector. Query the existing store first:

```sql
SELECT endpoint, friction_type, COUNT(*)
FROM api_friction_events
GROUP BY 1, 2
ORDER BY COUNT(*) DESC;
```

### LaunchAgent (`com.agentdesk.release.plist` + `launchd.env`)

The plist is generated, not hand-written; structural changes belong in the generator (`src/cli/init.rs`). Operator overrides go into `~/.adk/release/config/launchd.env`, which the generator and deploy scripts source. Pitfall: editing the plist directly drifts it from the generator and is reverted on the next `agentdesk emit-launchd-plist`. Use the env overlay for everything operator-tunable. The release plist also carries a generated soft `NumberOfFiles` limit clamped to the host hard limit; keep that in the generator so deploys preserve the FD budget without lowering a host-tuned hard limit.

### Workspace CLAUDE.md / MEMORY.md per agent

The former per-agent workspace CLAUDE/MEMORY directories were moved to `config/memories/archive/` on 2026-10-18. They have no runtime loader and are not canonical active prompt or memory surfaces. Workspace instructions belong in the actual workspace repository.

### Memento MCP-backed memory

MCP-backed Memento data is stored under the operator-private MCP server and is accessed through the `mcp__memento__*` tool surface. `/api/memory/*` is route-level dual-mode only where a bridge exists. `/api/memory/recall` and `/api/memory/forget` return `501` with `code: "memento_recall_unsupported"` / `code: "memento_forget_unsupported"` when runtime-active Memento is selected; they must not be treated as full MCP-backed Memento access until those bridges are implemented.

Audit MCP-backed memory with `mcp__memento__memory_stats` and `mcp__memento__context`. The private/group/global audience contract is owned by [`docs/memory-scope.md`](memory-scope.md): default writes use the configured group workspace and role agentId, group shared writes use that workspace and `default`, and global writes omit workspace with `default`. When a call accepts `workspace` and targets the AgentDesk workspace, pass `workspace=agentdesk`. Never use `AgentDesk` as `workspace` or `agentId`. Any content that has a canonical home in another row of this matrix (prompts, runtime config, policy files, skills, memory tiers) MUST NOT be mirrored into Memento. The Memento tool responses are authoritative for what they return — do not mirror Memento content back into repo files either.

### PostgreSQL local memory fallback

The fallback schema is owned by `migrations/postgres/0074_local_memory.sql`; `src/server/routes/memory_api.rs` only recalls, inserts, and deletes rows in the PostgreSQL `local_memory` table when Memento is unavailable or `ADK_FORCE_LOCAL_MEMORY=1` is set. This table has `workspace` metadata for route-level filtering, but it does not implement Memento `permanent` scope, promotion, or amend semantics.

Audit fallback memory separately from MCP-backed memory. Query the table directly with `psql "$DATABASE_URL" -c "SELECT id, topic, kind, workspace, created_at FROM local_memory ORDER BY created_at DESC LIMIT 20;"` or call `ADK_FORCE_LOCAL_MEMORY=1 curl -sf -X POST http://127.0.0.1:8791/api/memory/recall -H 'Content-Type: application/json' -d '{"limit":20}'` and verify the response reports `source: "local"` while recording `detected_backend`. Because MCP recall/forget bridges are still incomplete, fallback recall/forget only covers the PostgreSQL table, not the MCP-backed Memento store.

### Archived config snapshots

Backups and migration residues (`*.pre-*`, `*.bak`, `*.migrated`, plus the one-shot `config.backup-v1/` directory) are archive material only. The single allowed home is `~/.adk/release/config/.backups/YYYY-MM-DD/`. Pitfall: leaving snapshot files next to canonical config makes audit tooling noisier and risks accidental restore; move them with `scripts/archive-config-backups.sh` when config cleanup is in scope.

## Notes

- `~/.adk/release/config.backup-v1/` is a separate one-time migration archive. Leave it untouched unless a dedicated cleanup issue handles it.
- The settings precedence contract for YAML vs `kv_meta` runtime overrides lives in [docs/adr-settings-precedence.md](adr-settings-precedence.md).
- If `agentdesk.yaml` and a legacy file disagree, follow the current code rule: `agentdesk.yaml` wins and legacy files are migration inputs or stale snapshots.
- Current verified prompt files are flat `<role>.prompt.md` files. Do not document or edit `config/agents/<role>/IDENTITY.md` as canonical until those files actually exist and a dedicated migration changes the prompt layout.
- Memento scope (private / group / global) is owned by [`docs/memory-scope.md`](memory-scope.md). Config-domain split (runtime-config / dashboard / bot-settings) is owned by [`docs/config-domains.md`](config-domains.md).

## Symlink Rules

- Only documented compatibility aliases are allowed: `~/.adk/release/config/agents/_shared.md -> _shared.prompt.md` and `~/.adk/release/config/_shared.md -> agents/_shared.prompt.md`.
- The symlink target is canonical. Never edit `_shared.md` aliases directly, and do not replace an alias with copied prompt text.
- If an alias is missing, recreate the link from the canonical target during deploy/repair. Do not use symlinks to hide backup snapshots or introduce alternate config names.

## Deprecated References

- `~/.adk/release/config/bot_settings.json.migrated` was archived into `~/.adk/release/config/.backups/2026-04-24/` by `scripts/archive-config-backups.sh` on 2026-04-24 (#1098). The canonical surface is `agentdesk.yaml`; do not reintroduce legacy snapshot files beside canonical config.

## Code-Side Companion

This document answers "which file do I edit?" for runtime/config/operator
surfaces. The code-side companion that answers "which Rust module do I edit?"
for in-flight migrations and known-legacy paths lives under
[`docs/agent-maintenance/`](agent-maintenance/index.md) (#1279):

- [`agent-maintenance/change-surfaces.md`](agent-maintenance/change-surfaces.md) — canonical modules, giant-file warning and review map, `do_not_edit_without_migration_plan` list.
- [`agent-maintenance/discord-outbound-migration.md`](agent-maintenance/discord-outbound-migration.md) — per-callsite coverage map (#1006, #1175, #1280).
- [`agent-maintenance/known-legacy.md`](agent-maintenance/known-legacy.md) — intentionally-legacy modules with cleanup-owner issue numbers.

Prompt API path inspection (`scripts/check_prompt_api_routes.py`) reads flat staged `*.prompt.md` files and this checkout’s endpoint inventory; it skips symlinks.
Only explicit loopback URLs with literal ports in prose or sh/bash/shell fences are checked; comments, blockquotes, other fences and relative paths are excluded. A complete URL token counts no matter what precedes it; only a path continuing past its own closing quote (`/`, `$`, `{`, a quote, or `+`) reads as a shell join.
By default, unknown paths (exit 1) and unavailable inspection (exit 2) warn without blocking deploy; zero candidates means `no_applicable_urls`. Pass `scripts/deploy-release.sh --strict-prompts` to stop on either failure, preserving the checker exit code, before activating the new binary or restarting release. The flag survives lock re-execution and detached helpers through the deploy arguments.
Prompt staging remains optional in both modes: inspection runs only if `AGENTDESK_OBSIDIAN_AGENTS_SRC` explicitly names an existing directory. Otherwise staging and inspection are skipped and the existing mirror is retained (`missing_config` without an explicit source override, `missing_path` with one), even with `--strict-prompts`. An existing source with no applicable URLs is inspected successfully; it is not a missing-source skip.
On macOS upgrades, configure the existing `AGENTDESK_BUNDLE_ID` and
`AGENTDESK_CODESIGN_IDENTITY` locally before replacing a signed binary. A fresh
installation uses a neutral identifier; neither path migrates launchd labels,
keychains, or permissions. Sidecar requires an explicit
`AGENTDESK_SIDECAR_HOSTS` mapping such as `worker-a=office,worker-b=studio`.

This is source path lint, not runtime/method validation; doctor, binary route export, extraction contract alignment and mirror refresh verification remain separate.
