# Agent Onboarding Guide

End-to-end runbook for adding a new agent to AgentDesk through the dashboard
**Setup Wizard**, plus the failure-recovery procedure when a step half-applies
and a clear separation between two superficially similar surfaces:

- `/api/onboarding/*` — first-time **ADK installation** wizard (one-shot).
- `/api/agents/setup` — **per-agent** wizard, called every time a new agent is
  added or duplicated after ADK is already installed.

Tracking issue: [#1111](https://github.com/itismyfield/AgentDesk/issues/1111)
("docs/agent-onboarding.md + E2E smoke test + 2-week report template", 912-6).

Cross-references:

- [`docs/source-of-truth.md`](source-of-truth.md) — canonical edit paths the
  wizard mutates (`agentdesk.yaml`, prompts, workspaces, skills manifest).
- [`docs/recovery-paths.md`](recovery-paths.md) — broader recovery vocabulary
  used by the rollback section below.
- `dashboard/src/components/agent-manager/setupWizardHelpers.ts` — pure
  validators / body builders the wizard component imports.
- `src/server/routes/agents_setup.rs` — server endpoint behind the "Confirm"
  step, including the rollback logic this doc documents.

---

## 1. When To Use The Wizard

| Scenario                                            | Surface to use                                  |
|-----------------------------------------------------|-------------------------------------------------|
| First time bringing AgentDesk up on a fresh host    | `/api/onboarding/*` (ADK setup wizard)          |
| ADK is already running, **adding a new agent**      | Dashboard Setup Wizard → `/api/agents/setup`    |
| Cloning an existing agent under a new id            | Dashboard Setup Wizard (duplicate mode) → `/api/agents/{id}/duplicate` |
| Hotfixing `agentdesk.yaml` by hand                  | **Don't.** Use the wizard so the prompt / DB / skill manifest stay in sync. |

---

## 2. The 6 Wizard Steps

The wizard is implemented in
`dashboard/src/components/agent-manager/AgentSetupWizard.tsx` and the pure
validation/body builders in `setupWizardHelpers.ts`. The step IDs are stable
(`role`, `discord`, `prompt`, `workspace`, `cron`, `preview`).

### Step 1 — Role

| Field             | Required | Notes                                                                   |
|-------------------|----------|-------------------------------------------------------------------------|
| `agent_id`        | yes      | 2–64 chars, regex `^[a-zA-Z0-9_-]+$`. Becomes the canonical id everywhere (DB, workspace path, prompt destination). |
| `name`            | yes      | English display name shown in the dashboard header.                     |
| `name_ko`         | no       | Korean display name for Discord embeds. Defaults to `name`.             |
| `department_id`   | no       | Department badge / grouping; `null` means "no department".              |
| `avatar_emoji`    | no       | One-char emoji used in Discord avatars; not validated server-side.      |

### Step 2 — Discord

| Field        | Required | Notes                                                                          |
|--------------|----------|--------------------------------------------------------------------------------|
| `channel_id` | yes      | Create the channel in Discord or with `agentdesk discord channel-create --name <name>`, then enter its ID. |
| `provider`   | yes      | `claude` / `codex` / `antigravity` (alias `agy`). |
| Suffix hint  | auto     | `setupWizardHelpers.detectProviderSuffix` auto-fills the provider when the channel name (or `agent_id`) ends with `-cc` (`claude`), `-cdx` (`codex`), or `-ag` (`antigravity`). |

### Step 3 — Prompt

| Field                  | Required | Notes                                                            |
|------------------------|----------|------------------------------------------------------------------|
| `prompt_template_path` | yes (create mode) | Path to a template prompt file. Usually `~/.adk/release/config/agents/_shared.prompt.md`. The wizard copies this to `~/.adk/release/config/agents/<agent_id>/IDENTITY.md`. |

In **duplicate** mode the source agent's `IDENTITY.md` is copied byte-for-byte;
the template path is informational.

### Step 4 — Workspace

| Field         | Required | Notes                                                                  |
|---------------|----------|------------------------------------------------------------------------|
| Workspace dir | auto     | Always `~/.adk/release/workspaces/<agent_id>/`. Created empty.         |
| `skills`      | no       | Comma- / newline-separated skill names. Each must already exist under `~/.adk/release/skills/<skill>`. The skills manifest gets a `(skill, agent)` mapping appended. |

### Step 5 — Cron

| Field         | Required | Notes                                                                              |
|---------------|----------|------------------------------------------------------------------------------------|
| `cronEnabled` | no       | Off by default.                                                                    |
| `cronSpec`    | when enabled | At least 5 fields (standard 5-field cron). Validated client-side; runtime validation happens when the schedule actually fires. |

Cron is wizard-only metadata in the current release; the LaunchAgent /
scheduler integration is tracked separately and does **not** block agent
creation.

### Step 6 — Preview / Confirm

The Confirm step shows the aggregate validation result, then runs the
endpoint twice:

1. `POST /api/agents/setup` with `dry_run=true` — server returns the
   `planned[]` mutation list and any conflicts. Nothing on disk changes.
2. On "Apply", the wizard submits the same body with `dry_run=false`.

---

## 3. `/api/onboarding/*` vs `/api/agents/setup`

Both surfaces are reachable from the dashboard, but they answer different
questions:

| Question                                              | Surface                  |
|-------------------------------------------------------|--------------------------|
| "Is ADK installed on this host?"                      | `/api/onboarding/status` |
| "Validate the discord bot token"                      | `/api/onboarding/validate-token` |
| "Pick which provider bots own which channels"          | `/api/onboarding/channels`, `/api/onboarding/draft` |
| "Run the one-shot installer to materialize `agentdesk.yaml` for the first time" | `/api/onboarding/complete` |
| "Add a new agent now that ADK is installed"           | `/api/agents/setup`      |
| "Duplicate an agent into a new id + channel"          | `/api/agents/{id}/duplicate` (calls setup under the hood, sensitive fields stripped) |

Operationally:

- `/api/onboarding/*` writes to `~/.adk/release/config/agentdesk.yaml`'s
  global `discord:` section and writes the provider bot slots
  `discord.bots.provider` and `discord.bots.provider_2`. It is expected to
  run **once** per host and is idempotent only across re-runs of the same
  installer state machine; it is *not* designed to be re-invoked to add
  agents.
- `/api/agents/setup` is per-agent and idempotent: re-running with the same
  body returns `200 OK` with all steps `skipped`. The same endpoint is the
  inner call site for `duplicate`.

If a screen lets the user toggle between the two, the convention is:

- empty / fresh host → ADK setup wizard.
- host with `agentdesk.yaml` and ≥1 agent already → Setup Wizard for new
  agents. The dashboard checks `/api/onboarding/status` to decide which one
  to render first.

---

## 4. What `/api/agents/setup` Mutates

The preview lists the changes to the agent, its existing channel binding,
prompt, workspace, database row and skills. Check the targets before applying.
The server saves `agentdesk.yaml` after these steps succeed and then commits
the database transaction. If the commit fails, check the files before retrying.

---

## 5. Failure Recovery (Rollback Procedure)

If a setup step or the configuration write fails, the server tries to
undo the changes. The response lists the steps it reversed in `rolled_back`.
If the request times out, check the setup log under `config/.audit/` before
retrying.

Compare the response and the log with your backup.
Check `created`, `skipped` and `rolled_back` before undoing anything. Keep
pre-existing files, workspaces and shared settings.

If setup added a skill mapping, open `skills/manifest.json` under the runtime
root. In the affected skill's `workspaces` list, remove only the agent ID
added by this setup. The `providers` list contains provider names that other
agents may use.

Validate the restored configuration with
`agentdesk config validate config/agentdesk.yaml`. Run the wizard preview
again and resolve any conflicts before applying.

---

## 6. Duplicate

`POST /api/agents/<id>/duplicate` takes a small allow-listed body
(`new_agent_id`, `channel_id`, optional `name`/`name_ko`/`avatar_emoji`/
`provider`/`skills`) and:

1. Loads the source agent's metadata.
2. Resolves the source `prompt_path` (or falls back to the conventional
   `config/agents/<source_id>/IDENTITY.md`).
3. Calls `agents_setup::setup_agent` internally with the new id, the new channel
   and `name` / `name_ko` / `avatar_emoji` (from the request body, else from the
   source), so the single `agentdesk.yaml` write already contains them.

Sensitive fields **explicitly excluded** from duplication, even if the
caller tries to inject them:

- `id` / `agent_id` — locked to `new_agent_id`.
- `discord_channel_id` (raw column) — must come from the request `channel_id`,
  never the source row.
- `token`, `api_key`, `system_prompt` — never copied. The new agent's prompt
  comes from the *source's `IDENTITY.md`*, not from any body parameter.
