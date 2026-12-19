# ADR: Settings Precedence And Persistence

Status: accepted
Date: 2026-04-11

## Context

AgentDesk settings already span multiple storage surfaces:

- `agentdesk.yaml`
- `kv_meta['settings']`
- `kv_meta['runtime-config']`
- whitelisted individual `kv_meta` keys
- onboarding-specific keys and flows

The problem is not that there are multiple stores. The problem is that operators and dashboard code need an explicit contract for each surface:

- who owns the canonical write path
- which baseline wins on restart
- whether a live override persists or gets re-seeded
- whether the surface is full-replace, patch, or derived metadata

Trying to force everything into one physical store would hide these differences and push risk into ad hoc merge logic.

## Decision

We keep per-surface storage, but every settings surface must declare:

1. canonical owner
2. precedence chain
3. persistence and restart semantics
4. write contract
5. whether the surface is editable or read-only metadata

## Surface Matrix

| Surface | Canonical owner | Precedence / baseline | Persistence / restart | Write contract |
| --- | --- | --- | --- | --- |
| Company settings JSON | Dashboard general settings UI and any caller that owns the merged JSON document | No YAML baseline. `kv_meta['settings']` is the canonical document. | Persists until explicitly replaced. Restart does not rebuild it from YAML. | `PUT /api/settings` is full replace. Callers must merge hidden keys themselves. |
| Runtime config | Dashboard live-runtime controls | hardcoded defaults -> `agentdesk.yaml runtime:` -> `kv_meta['runtime-config']` override JSON | Explicit live overrides apply immediately and survive restart ahead of YAML unless `runtime.reset_overrides_on_restart=true`. Non-explicit saved values rebase onto YAML/defaults. | `PATCH /api/settings/runtime-config` atomically sets or clears individual overrides and returns the GET projection. `PUT` retains explicit replacement and metadata-less update semantics. |
| Config keys | Dashboard context and relay controls | hardcoded defaults -> YAML sections (`runtime:`, `kanban:`) -> individual `kv_meta` rows | YAML-backed keys are re-seeded on restart. Hardcoded-only keys keep their DB override unless the reset flag is on. Read-only entries are surfaced as config metadata only. | `PATCH /api/settings/config` writes editable keys only. `GET` returns effective value plus baseline metadata. |
| Onboarding / secrets | Onboarding wizard | Dedicated onboarding keys and flows, not general settings | Persist until onboarding updates them. | Managed only through `/api/onboarding/*` and onboarding-specific helpers. |

### Organization and channel configuration

`~/.adk/release/config/org.yaml` is an optional organization schema. It retains agent/channel, workspace, shared-prompt and provider authentication/recovery definitions. Role bindings, workspaces and shared prompts use agentdesk YAML first, then org.yaml; registered channel lists give agentdesk YAML precedence over duplicate org.yaml IDs. The existing org.yaml loader and its error behavior are unchanged.

`agents[].channels.<provider>.thread_inherit` is a YAML boolean with default `true`. It is read through the validated snapshot at intake and is classified `live`; a valid reload updates future intake. It controls thread parent role/workspace/memory and placement-policy inheritance. Legacy `threadInherit` in `role_map.json` is ignored. No migration command or compatibility fallback is provided, and org.yaml is not absorbed or removed.

### Keys resolved through `settings::resolve`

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

The Discord daemon reads the context-threshold rows from `kv_meta` directly each turn. When the read fails it still resolves from YAML and the defaults, and logs one warning per outage with the sources it fell back to.

## Seeding Ownership

- Only the node that owns shared configuration sync seeds YAML into `kv_meta` at boot: a node with `cluster.enabled: false`, or the `cluster.role: hub` node (`shared_config_sync_enabled`). It writes the config-key seeds, `server_port`, the `runtime-config` blob and the repo and agent rows (`startup_reseed`).
- Runner and auto nodes never seed. Their `startup_reseed` fails until `server_port` and `runtime-config` exist, so the kv layer every node resolves against is the one the hub seeded.
- The YAML layer stays per node: each node resolves against its own YAML snapshot. A hub-seeded value that outranks YAML under the key's rule therefore applies on every node, while a seeded gate default defers to each node's own YAML.

## Representative Contracts

### `/api/settings`

- Canonical store: `kv_meta['settings']`
- No YAML baseline
- Full-replace contract
- Server strips retired legacy keys before storing
- Callers must re-send merged JSON if they want hidden keys such as `roomThemes` to survive

### `/api/settings/runtime-config`

- `GET` returns:
  - `defaults`: hardcoded + YAML baseline
  - `current`: defaults with valid saved values merged on top; unsupported keys and invalid saved values are omitted
  - `explicit_keys`: supported stored overrides marked explicit
- `PATCH` merges submitted keys in one transaction, leaving omitted keys unchanged. A typed value sets an explicit override; `null` removes both the override and its explicit marker so the baseline applies. The response has the same shape as `GET`. The reserved metadata key, unsupported keys, and invalid types reject the whole request with HTTP 400 without echoing the raw input.
- `PUT` with `__runtimeConfigExplicitKeys` replaces the stored override object and honors the exact list of valid submitted keys, including an intentionally empty list. Without metadata, valid submitted keys become explicit and omitted valid explicit overrides are preserved. Unsupported keys and invalid types reject the whole request with HTTP 400 without echoing the raw input.
- `agentdesk config get` includes the reserved metadata in its current-value object so piping that JSON back to `agentdesk config set` preserves the existing `explicit_keys` list.
- This is a live-tuning surface, not a durable YAML editor
- Rust readers resolve a key through `settings::resolve`, which returns the value with its `source` (`kv_override`, `yaml` or `default`); `/api/health/detail` shows `enabled_source` and `danger_pct_source` in `rate_limit_dispatch_gate`.

### `/api/settings/config`

- `GET` returns per-key metadata:
  - `value`: effective current value
  - `baseline`: restart baseline for the key
  - `baseline_source`: `yaml`, `hardcoded`, or `config`
  - `override_active`: whether the effective value currently differs from baseline
  - `editable`: whether the API accepts writes for this key
  - `restart_behavior`: machine-readable restart rule such as `reseed-from-yaml` or `persist-live-override`
- `PATCH` writes only editable whitelisted keys
- `server_port` is intentionally read-only metadata even though it is visible in this surface

## Operator Rules

- Changing a YAML-backed key from the dashboard is a live override, not a YAML edit.
- If a key reports `restart_behavior = reseed-from-yaml`, the dashboard value is temporary until reboot.
- If a key reports `restart_behavior = persist-live-override`, the DB override is the restart value until someone changes it or enables reset-on-restart.
- Read-only metadata such as `server_port` must not be exposed as a writable live setting.

## Local Verification Notes

Representative local checks backing this ADR:

- `/api/settings` replaces the stored JSON document instead of patch-merging it.
- `/api/settings/config` distinguishes YAML-backed keys from hardcoded-only keys, and now exposes restart metadata for that difference.
- `/api/settings/runtime-config` returns merged `current` values over `defaults`, confirming the baseline/override split already used by the dashboard.

## Follow-up Boundary

Any new settings surface should not be added to the general settings UI until it declares:

- canonical owner
- precedence chain
- restart semantics
- mutability (`editable` vs read-only metadata)
- API contract shape
