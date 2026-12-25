# Provider profile fallback

Managed Discord requests automatically use other registered accounts of the same provider: Claude and Codex. Accounts must already be logged in. Antigravity uses its default account. Optional `org.yaml` configuration:

```yaml
provider_auth_fallbacks:
  codex: {fallback_profile: codex-backup, priority: [codex-team, codex-personal], include_remaining: true}
  claude: {priority: [claude-work, claude-personal]}
```

Order: configured channel/agent/provider primary → `fallback_profile` → `priority` in list order → remaining same-provider profiles sorted by ID; duplicates are removed. Defaults: enabled, remaining accounts included. `cooldown_secs` (1 to 86400) is still accepted but has no effect. `include_remaining: false` restricts backups to explicit entries; `enabled: false` restores fixed-account routing. A named primary never implicitly falls back to the system `default`; list it explicitly if desired. Invalid/cross-provider references reject configuration. Explicitly referenced profiles must be detached before unlinking.
Fresh usage at or above the dispatch pressure threshold prefers another account before launch (100% by default); unknown/stale/failed usage does not. Admission and launch use the same threshold and staleness window to identify healthy accounts, including the agent's most recent persisted runtime overrides on the serving node. If every candidate is pressured, session launch still uses the configured primary so the CLI remains accessible for another model or tool. Automated dispatch admission continues to defer when all candidates are pressured. Disabling the pressure gate restores the 100% exhaustion threshold for account selection. A sticky account must still satisfy that policy to take priority over the configured primary. A running turn that fails does not move to another account by itself; the next launch selects again. Durable agent-recovery account pins take precedence.
Healthy accounts stay selected to preserve sessions; switches use existing account markers and discard foreign resume state. Selection is process-local (24-hour idle retention), reset on restart and independent on other nodes. Admission policy overrides are also local, replaced on each admission and removed when the agent binding disappears. Before admission on a node, selection uses its live YAML pressure policy. Saved primary, provider and model do not change. Scope: managed Discord launches and dispatch admission; standalone one-shot calls without a channel keep existing behavior. Configure via YAML; no dashboard controls are added.

See [AI Limits Tracker ingestion](tracker-usage-ingest.md) for collecting external usage into the same provider and profile IDs.
