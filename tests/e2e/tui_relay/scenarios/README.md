# TUI relay scenario execution contract

**`coverage_class: live` YAML files are manual execution specifications and are
not executed in CI.** Their presence is not evidence that a live relay test ran.
No dedicated live E2E CI lane is provided. Release deployment conditionally runs
the small operational smoke subset listed below; it does not execute this whole
directory. Reclassifying live scenarios as fixtures is separate work.

## Classification and CI evidence

The current inventory is **45 active YAML files: 40 live, 2 fixture, 3 unsupported**.
The [original audit in #6026](https://github.com/itismyfield/AgentDesk/issues/6026)
counted 35 files, including 30 live specifications; those counts are historical.
The six live specifications added since (`E-37`, `E-50`–`E-54`), retirement of
`E-32`–`E-34`, and additions of `E-60`–`E-62`, `E-63`–`E-64`, `E-68` and `E-8322` account for the difference. Retired
manual specifications are archived in `retired/` and excluded from the active
top-level scan; fixture and known-gap counts are unchanged.

| `coverage_class` | Meaning | CI execution |
| --- | --- | --- |
| `live` | A specification requiring live runtime/provider boundaries; all current rows declare `agent_mode: real_live`. An operator must select and run it with the required environment. | The census inventories and excludes these rows; it does not execute their steps. |
| `fixture` | Deterministic local replay without Discord, tmux, dcserver or provider contact. `E-24` and `E-25` cover parser/finalization behavior. | The census replays these two fixtures through production parsers. A fixture PASS cannot satisfy live relay acceptance. |
| `unsupported-known-gap` | An unimplemented boundary with acceptance criteria and a machine-readable `skip_reason` (`E-26`, `E-27`, `E-28`). | Inventoried and excluded, never counted as passing live coverage. |

`agent_mode` describes provider contact (`none`, `controlled`, `real_live`);
`coverage_class` describes the evidence class, not a CI schedule. Metadata such
as `--required-agent-mode real_live` and `--required-coverage-class live` checks
the selected run's evidence; it does not arrange a run.

The `rust_tests` workers run
`services::discord::tui_prompt_relay::tests::scenario_census_e2e` in the single nextest run, and
`rust_build` requires it on that run's list
([`.github/workflows/ci-pr.yml:898`](../../../../.github/workflows/ci-pr.yml#L898)).
Its independent pins remain `CENSUS_FIXTURE=2`, `CENSUS_LIVE=40`, and
`CENSUS_UNSUPPORTED=3`
([`scenario_census_e2e.rs:30`](../../../../src/services/discord/tui_prompt_relay/tests/scenario_census_e2e.rs#L30)).
Only `fixture` rows are runnable there: `is_runnable` (`:106`) selects inputs for
`runnable_scenarios_replay_their_declared_markers_through_production_parsers`
(`:314`). Python harness unit tests are wired under the
`TUI relay e2e harness unit tests (#5065/#5997)` guard in
[`scripts/ci/checks.d/0510-tui-relay-e2e-harness-unit-tests-5065-5997.sh`](../../../../scripts/ci/checks.d/0510-tui-relay-e2e-harness-unit-tests-5065-5997.sh);
mocked/local checks do not execute the live specifications.

## User-feature claims

The [handwritten feature rows](../../../../docs/user-feature-map.rows.yaml) and
scenario YAMLs are inputs to the [generated feature map](../../../../docs/user-feature-map.md)
and [coverage JSON artifact](../../../../docs/e2e/multi-provider-e2e.md#user-feature-coverage-metadata).
Edit the inputs and validate them from the repository root.

```bash
python3 scripts/generate_user_feature_map.py --validate --base-ref origin/main
python3 scripts/generate_user_feature_map.py --output-dir target/user-feature-map --base-ref origin/main
```

`feature_coverage.schema: 1` contains `claims` keyed by `feature_id`, explicit
`host`, `provider`, `surface`, `state`, and `qualifiers`; `assertion_ids` names
existing assertion operations. The [schema guide](../../../../docs/e2e/multi-provider-e2e.md#user-feature-coverage-metadata)
defines the exact claim contract. A claim needs every required assertion from
its matching handwritten row, an explicit compatible TUI cell, and operations
present in both this YAML's `assertions` and the shared runner registry.
Pipe cells and empty orchestration cells do not imply a supported TUI claim.
Thread/busy claims also require actual supported surface/state witness operations;
metadata alone cannot implement those operations.

The handwritten feature rows also carry `needs_live` and `test_names`.
`needs_live: true` means the complete user-visible contract still needs live
execution evidence, including when supporting unit tests already exist.
`test_names` references existing definitions as
a relative Python file with `::Class.test_method` or a relative Rust file with `::test_fn`. A declaration
establishes a source link only: it neither runs that test nor records PASS,
execution count, current-head freshness, or provider/Discord contact. Empty
lists remain valid when no matching implementation test has been identified;
pending operations are not replaced by invented test names.

A scenario can link a narrower part of a feature without making a claim:

```yaml
feature_coverage:
  schema: 1
  references:
    - feature_id: cancel-stop
      scope: "Idle stop reply UX only; legacy_automation/unspecified does not prove human input preservation or tui_o output."
      needs_live: true
```

`references` may stand alone or accompany `claims`. Each `scope` states the
part described by existing actions/assertions and the remaining source,
provider, host or output-profile differences. References contribute zero to
`covered`, even when their live scenario or named unit test exists. Only a
claim satisfying the exact row combination and every required assertion can
fill a feature cell.

The initial declared coverage therefore remains **4 cells**, all common
message delivery claims from `E-50`/`E-51`. References from `E-18`, `E-19`,
`E-30`, `E-37`, `E-50`, `E-51` and `E-54` document existing partial contracts;
they do not fill reset/clear acknowledgement and identity, human cancellation
preservation, Herdr identity checks that are N/A, or actual effort/model
application. Reaction, busy injection and thread host/output requirements stay
pending. The runner operations `reaction_history`, `busy_injection_within`,
`thread_session_started` and `session_host` (driver guide) are attached to `E-63`
and `E-14`, but no claim uses them, so those rows still list pending assertions. These counts are generated from the inputs and are not live PASS
counts.

The separate S0 catalog is absent from this main baseline. This change does
not create a handwritten substitute for that catalog. When it lands, refresh
it with its official generator, then regenerate and check the feature map
using the commands above. Generated files must be refreshed by their owning
generators; landing does not authorize editing counts or generated output by
hand.

Initial claims in `E-50`/`E-51` cover common message delivery only. Their
`send_discord_prompt` step calls `DiscordClient.send` with `channel_id` and
`content`; the send API defaults to source `system` and the announce bot
(`scripts/e2e/tui_relay/discord.py`, `src/services/discord/outbound/send_api.rs`).
That transport is `input_source: legacy_automation`, not human input.
`output_path: unspecified` records that these assertions do not observe a
specific Legacy or `tui_o` receipt/profile. These claims cannot fill a more
specific output-path or input-source row. The clear acknowledgement wait is
not an assertion claim for the full reset/clear feature.

Coverage here means a supported **live specification**, not a passed run.
Fixture, known-gap and retired specifications never fill live feature cells.
Missing operations remain `pending_assertions` with an issue, reason and source
applicability in the handwritten rows. The initial reaction, busy-injection,
fresh-thread and thread host/output contracts remain gaps; no new runtime
assertions are introduced by this metadata. Actual execution, freshness and
head/instance evidence are reported separately by the E2E runner.

## Why live specifications do not run in CI

The issue's audit identified seven prerequisites that the census job does not
provision:

1. A running dcserver exposing `/api/health` and `/api/health/detail` with mailbox
   evidence. Discord POSTs go through that server; Discord credentials belong
   to the server, not the Python runner.
2. `tmux` on the runner for pipe/TUI session inspection and key injection.
3. Authenticated real model sessions for the original four-cell matrix:
   `claude-pipe`, `claude-tui`, `codex-pipe`, `codex-tui`. Later Herdr scenarios
   additionally need their declared backend and isolated-server prerequisites.
4. Dedicated Claude/Codex E2E channels bound to the tested workers, plus a
   thread channel for `requires_thread_channel` scenarios.
5. Isolation from unrelated work. Live rows declare `isolation: required`;
   cross-cell `E-11` refuses dispatch when foreign live mailbox/session state
   makes the run unsafe.
6. A separate wall-clock budget. The original audit counted about 3.3 hours of
   declared waits, not measured elapsed time. The census runs inside the
   `rust_tests` workers' 75-minute timeout
   (`ci-pr.yml:1113`); it is not a live-matrix time budget.
7. A disposable environment for destructive cases, including pane termination
   and dcserver restart. These require explicit destructive opt-in.

## Manual execution

Run from the repository root with Python 3 and PyYAML installed. Prepare the
dedicated worker, channel, authenticated provider session, server and isolated
runtime directory first. The variables below must identify that E2E environment:

```bash
python3 scripts/e2e/run_tui_relay.py \
  --base-url "$E2E_BASE_URL" \
  --cell claude-tui --channel-id "$E2E_CHANNEL_ID" \
  --queue-runtime-root "$E2E_RUNTIME_ROOT" \
  --scenarios tests/e2e/tui_relay/scenarios --filter E-1 \
  --required-agent-mode real_live --required-coverage-class live \
  --output out/e2e/tui_relay/manual-e1
```

Add `--dry-run` to inspect the plan first; a dry run is not execution evidence.
`--filter` uses exact comma-separated IDs and `cells` must include the requested
cell; an ID the cell does not run is refused with exit 2. The default per-scenario reset cancels inflight work and truncates relay
queues, so the explicit runtime root and dedicated channels matter. Use
`--no-reset-before-each` when the selected scenario requires session continuity.
Destructive scenarios require both `--allow-destructive` and
`AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1`; restart scenarios also need an appropriate
`--restart-script`. Restart steps do not name a server: the run restarts the one
`--base-url` points at (port 8791 release, 8797 dev), or `--restart-target-override`
(`AGENTDESK_E2E_RESTART_TARGET`) on other ports, falling back to release. A
scenario target or override that disagrees with the port is refused before any
send. Thread scenarios need `--thread-channel-id`.

For live E-9, E-19, E-53, E-54 and E-63 steps that use `operator_baseline`,
export `AGENTDESK_E2E_RELAY_POLICY` from the private deployment configuration.
List the exact approved health reasons, including any channel suffixes, in
`allowed_degraded_reasons`. Use `[]` when no reasons are approved. Restart
readiness and final health checks use the same list when they request the
baseline.

Live `claude-tui` E-22 reads `e22_channel_id` from the same JSON object. Set
it to the channel approved for the duplicate-marker exception. The exception
requires that ID to match the scenario target passed via `--channel-id`. This
example uses fictional IDs.

```bash
export AGENTDESK_E2E_RELAY_POLICY='{"allowed_degraded_reasons":["tui_o:released:42"],"e22_channel_id":"43"}'
```

Dry runs show the planned steps. Herdr uses row health and applies the
standard duplicate-marker assertion to E-22.

`E-11` and `E-17` have `cells: []` and are owned by the matrix orchestrator;
the single-cell driver does not execute them. For that matrix, pass the isolated
environment's own configuration and runtime root explicitly:

```bash
python3 scripts/e2e/run_multi_provider_matrix.py \
  --config "$E2E_CONFIG" --base-url "$E2E_BASE_URL" \
  --queue-runtime-root "$E2E_RUNTIME_ROOT" \
  --output out/e2e/tui_relay/manual-matrix --dry-run
```

`E-54` also lists `claude-herdr`. A Herdr cell does not run its tmux steps but
the cases in [`herdr_stop.py`](../../../../scripts/e2e/tui_relay/herdr_stop.py):
`E-54-AB` stops a hold with `!stop`, sends an idle `!stop` 15s later whose single
no-active-turn reply is the early-idle witness, and requires the late sentinel to
stay absent past the hold. `E-54-C` sends a follow-up during a hold; it must be
delivered with no not-delivered or not-kept notice, and remains a known gap
(`known_gap.herdr_profile`) until then. Run it with `--cell claude-herdr`,
`--herdr-endpoint` and the destructive opt-in. Without that opt-in the scenario is
skipped and the coverage gate reports `coverage_class_actual=unsupported-known-gap`.

[`E-8322`](8322-interrupted-tool-result.yaml) is manual-only and excluded from
default sweeps, the continuous bundle, and deployment smoke. Select only
`--filter E-8322 --cell claude-herdr` on a prepared isolated, non-canary cell
after the writer fix is deployed. Prepare a `tui-live` dev instance with
`features.herdr_claude: true`, `features.tui_writer: true`, and
`features.tui_turn: true`, a private Claude login (`prepare --claude-login`),
and a verified live startup receipt. The native Claude executable must match
the instance declaration and its transcript must live under the private
instance root. A shell launcher or shared Claude profile is not sufficient.
The Herdr opt-in binds only the declaration's Claude channel. A stock `tui-live` instance has no Herdr channel.
Use the instance's loopback URL, declared Claude channel, and private root:

```bash
AGENTDESK_E2E_ALLOW_DESTRUCTIVE=1 python3 scripts/e2e/run_tui_relay.py \
  --base-url "$E2E_BASE_URL" --channel-id "$E2E_CHANNEL_ID" \
  --queue-runtime-root "$E2E_RUNTIME_ROOT" \
  --dev-instance-base "$E2E_INSTANCE_BASE" --dev-instance-id "$E2E_INSTANCE_ID" \
  --handoff-to-agent claude --handoff-from-agent codex \
  --herdr-endpoint "test-$E2E_INSTANCE_ID" --herdr-isolated-server \
  --filter E-8322 --cell claude-herdr --allow-destructive --no-reset-before-each \
  --required-agent-mode real_live --required-coverage-class live
```

The runner must prove the current lease and exact provider execution belong to this run
before sending a signal. It does not restart dcserver or terminate the host.

The run distinguishes a relayed residual assistant body with no recovery
notice from a provider-exit notice when there was no residual body. An
unobserved branch remains unmeasured. Unknown exit cause, missing matching
Herdr event, or missing same-session tool-result evidence does not count as
live GREEN. YAML registration is not evidence that the live run happened.

Inspect each selected YAML's prerequisites and acceptance criteria before live
execution. In particular, `E-36` needs exclusive `--filter E-36`,
`--phase-deadline-s 3540`, and `--e36-intake-log`; unfiltered sweeps omit it.
`E-63` restarts while its turn is busy, so it needs the default kickstart restart;
a `--restart-script` that drains live turns first would move the restart past the turn.
Feature-gated scenarios also require an accurate `AGENTDESK_E2E_FEATURES`
attestation, as described in the [driver guide](../../../../docs/e2e/multi-provider-e2e.md#driver).
Inspect `report.<cell>.json` for executed, failed, skipped/dormant and unevaluable
outcomes and actual provider contact. A skipped row or zero executed scenarios
does not establish live coverage.

## Automatic post-deploy smoke is a subset

After `DEPLOY_OK`, [`scripts/deploy-release.sh`](../../../../scripts/deploy-release.sh)
runs the `smoke-disposition region` in [`post_deploy_smoke.sh`](../../../../scripts/e2e/post_deploy_smoke.sh).
It calls `_run_post_deploy_functional_smoke`. Its default `full` scope
conditionally selects these live specifications:

| Scenario | Operational check and selection | Source function |
| --- | --- | --- |
| `E-1` | Headless relay round-trip on the configured relay cell (default `claude-tui`); not applicable when Herdr owns that channel. | `_post_deploy_smoke_check_relay_round_trip`, `--filter E-1` |
| `E-35` | Normal Discord short turn with exact durable receipt and covering frontier on the resolved relay cell; not applicable when Herdr owns that channel. | `_post_deploy_smoke_check_durable_record`, `--filter E-35` |
| `E-50` | Consecutive Claude turns, `!clear`, then a new-session turn; selected only for a `claude-*` relay cell. | `_post_deploy_smoke_check_turn_scenarios`, `_post_deploy_smoke_run_turn_scenario E-50` |
| `E-51` | Consecutive Codex turns, `!clear`, then a new-session turn; configured Codex cell defaults to `codex-tui`. | `_post_deploy_smoke_check_turn_scenarios`, `_post_deploy_smoke_run_turn_scenario E-51` |

Defaults are declared by `POST_DEPLOY_SMOKE_SCOPE`, `POST_DEPLOY_SMOKE_RELAY_CELL`
and `POST_DEPLOY_SMOKE_CODEX_TURNS_CELL` in the deploy script's initialization.
To override the defaults, set these variables before deployment:

| Variable | Default | Effect |
| --- | --- | --- |
| `AGENTDESK_POST_DEPLOY_SMOKE_RELAY_CELL` | `claude-tui` | Selects the E-1 relay cell and, for a Claude cell, E-50 (60 seconds per prompt turn). |
| `AGENTDESK_POST_DEPLOY_SMOKE_CODEX_CELL` | `codex-tui` | Selects the E-51 cell. An unconfigured cell is skipped. |
| `AGENTDESK_POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S` | 150 | Caps the entire E-51 run, including `!clear`, in seconds. |
| `AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S` | 600 | Bounds the wait for startup recovery in seconds. A timeout records a coverage gap, not a failure. |
| `AGENTDESK_POST_DEPLOY_SMOKE_LOG_LINES` | 500 | Limits the [post-restart log sample](../../../../scripts/e2e/post_deploy_smoke_log.sh) to this many recent lines. |
| `AGENTDESK_POST_DEPLOY_SMOKE_WARN_LIMIT` | 5 | Triggers a finding at this many fail-closed WARN lines in the sample. |
| `AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE` | `off` | Failures write a local draft. Only `confirmed` also requests live issue creation for a confirmed regression. |

In `_run_post_deploy_functional_smoke`, `AGENTDESK_POST_DEPLOY_SMOKE_SCOPE=api` or
unconfirmed startup recovery leaves all four **not evaluated**.
`_post_deploy_smoke_check_relay_round_trip` records `relay E-1=skipped` for standby,
disabled gateway, missing channels and unproven/busy target state.
`_post_deploy_smoke_check_durable_record`'s `E-35 channel unavailable` check and
`_post_deploy_smoke_check_turn_scenarios`'s `E-1 resolved no relay channel` check
make `E-35/E-50/E-51` depend on the relay channel resolved during `E-1`.
`_post_deploy_smoke_run_turn_scenario` performs a fresh `post_deploy_turn_smoke.py preflight`.
Before the first scenario message the smoke records the relay cell's session host
(`relay cell=… path=herdr|tui`, from `session_hosts.herdr.channels`) and waits, at most
`AGENTDESK_POST_DEPLOY_SMOKE_GATEWAY_READY_S` seconds, until `/api/health/detail` shows a
recovered, connected gateway and a Discord read of the channel answers; not ready by then is
one FAIL and no scenario runs. On a Herdr-owned relay channel `E-1` (headless `turn/start`
is refused there by design) and `E-35` (Herdr has no durable receipt/frontier proof) are each
reported once as not applicable. `E-50`/`E-51` pass only when every marker body arrived
exactly once; a visible `!clear` refusal is a FAIL that quotes the reply. Each verdict line
carries `path=` and the per-step durations.
These conditions mean a successful deployment does not imply that any particular live scenario ran.
Before E-1, `cell-reset` acquires each configured legacy TUI E2E cell's existing driver lease and always inspects the turn lease; only for residue performs CAS release and `!clear`, preserving idle cells without residue (inflight without a lease needs only `!clear`).
A foreign driver lease skips that cell; reset failure blocks only that cell's scenarios and is reported without stopping the other cells.

The `smoke-disposition region` is fail-open after a healthy deploy;
`_run_post_deploy_functional_smoke` results need their own evidence.
[`post_deploy_turn_smoke.py`](../../../../scripts/e2e/post_deploy_turn_smoke.py)'s
`main` registers `cell-guard`, `cell-reset`, `reset-status`, `cell-path`, `quota`, `gateway-ready`, `preflight` and `judge`,
while the deploy script invokes the scenario runner. The judge evaluates its report
and run-scoped dcserver log excerpt; it is not an additional live execution lane.

The separate [relay-continuity runbook](../../../../docs/runbooks/post-deploy-relay-continuity-smoke.md)
is operator-invoked: its wrapper runs `E-9,E-19` with explicit `--confirm-live`
and a deploy/restart command. Those scenarios are not part of the automatic
four-scenario smoke above. Neither path establishes CI coverage for the whole
live inventory.
