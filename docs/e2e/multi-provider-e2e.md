# Multi-Provider Discord E2E

Run live scenarios from outside the dedicated E2E worker channels. Start with
the [scenario execution contract](../../tests/e2e/tui_relay/scenarios/README.md)
for prerequisites, single-cell and matrix commands, coverage classes and the
automatic deployment subset. Use the selected scenario’s `cells` list to choose
a supported worker. A dry run or fixture cannot establish live coverage.

## Provider input and CLI conformance

`GET /api/provider-cli` lists the installed catalog. Settings shows conversation
features even for providers without extra account slots. Read `supports_resume`
and `supports_attachments` independently. A missing flag means unknown. A false
flag can carry `resume_unavailable_reason` or `attachments_unavailable_reason`.
The same catalog decision applies to explicit `/resume` and to files in both
direct and forwarded messages, before downloads and session changes. A plain
message needs neither capability. `/restart` still follows the existing restart
policy, including a fresh session when there is no usable session ID.

| Installed provider | Resume source | Attachment input | Execution check |
| --- | --- | --- | --- |
| Claude | Project transcript | Uploaded file record in the prompt | One text reply on stdout |
| Codex | Rollout | Uploaded file record in the prompt | Completed agent message, cancellation and failed exit |
| Antigravity (agy) | Conversation | Uploaded file record in the prompt | One recorded ACP prompt and reply, simple execution refused |

A descriptor selects existing session features, declares accepted inputs and
supplies the display metadata. Enabling a feature requires an implementation
that can consume it. The isolated `limited-cli` registration uses an injected
command, stdin text and a single final line. Identical final lines represent
one reply. Conflicting lines and unsuccessful exits fail the request. The
registration stays out of discovery, channel bindings and the installed
catalog. An unregistered name cannot select a binary.

Use a dedicated adapter for a different wire protocol, authentication or
launch policy, stream framing, session storage or shutdown handshake. For
example, agy needs an ACP channel even when the requested result is plain text.
A capability declaration alone cannot supply that protocol.

Run `provider_cli_checks_declared_features_against_execution` with the registry
invariant on Unix. The mock process must exit on cancellation and expiry. It
also writes a plausible answer before exiting unsuccessfully for advertised
resume and attachment probes. Both declarations must fail conformance.
`provider_command_errors_show_their_cause_and_guidance` and
`forwarded_inputs_reach_live_intake` exercise the same registration through
the slash command and the message gateway using local Discord responses.

## Scenario evidence

A `wait_for_discord_text` step (or an `E-36` request) with `relay_author: provider`
matches only bodies posted by the cell's provider bot, and `provider_text_present`
applies the same author check to the final presence assertion. Notify and
command bot posts that quote a marker therefore never count as delivery.
`E-1`, `E-2`, `E-36`, `E-50` and `E-51` scope every turn marker.

E-20 sends two requests to the same channel and provider concurrently through
the configured turn/start handoff. Both responses must come from that provider,
each marker must be posted exactly once, and the mailbox must drain. E-23 adds
a real Claude tool gap and requires one standalone completion summary after the
complete body. E-52 requires all three provider-authored replies in order and
one completion summary per turn.

Use the matrix runner for cross-cell concurrency (E-11) and foreign-active
restart refusal (E-17). Neither can be proved by a single-cell result.

The single-cell driver can select [E-35](../../tests/e2e/tui_relay/scenarios/E-35-durable-delivery-record.yaml)
on either hc cell. [Automatic deployment smoke](../../scripts/e2e/post_deploy_smoke.sh)
marks this check inapplicable on hc. A successful E-1 round trip does not
establish durable delivery. For a manual E-35 run, the [delivery probe](../../scripts/e2e/tui_relay/durable_delivery.py)
requires exactly one `posted` entry for the response message ID in
`o_store/<channel>/ledger.jsonl`. Its serial must match a preceding `prepared`
body for that channel and provider. A missing receipt fails the scenario.

## Driver

Check `python3 scripts/e2e/run_tui_relay.py --help` for single-cell options
and `python3 scripts/e2e/run_multi_provider_matrix.py --help` for matrix options.
The matrix writes `matrix.json` and one report per pass and cell.

The driver writes `report.<cell>.json` so both cells can share one `--output` directory without overwriting each other’s reports. Per-cell lease
files (`/tmp/agentdesk-e2e-relay.<cell>.lease`) let cells run in parallel from
separate operator sessions. The top-level report includes `agent_mode_totals`,
`coverage_class_totals`, `coverage_class_violations`, and
`real_provider_contacted`; individual scenario rows include the provider,
runtime, worker agent, channel id, run id, raw failure attribution,
`coverage_class_actual`, and whether a real provider was contacted.

Cell report schema version 2 adds feature accounting while retaining the existing
`pass`/`fail`/`skipped` scenario totals. Consumers must ignore unknown fields and
must not sum every value in `totals`: the additional counts describe coverage.
For feature-gated scenarios, `AGENTDESK_E2E_FEATURES` is an explicit operator attestation
of the target's enabled features. Set it to an empty string to attest that all
gated features are disabled, or to a comma-separated list such as
`two_message_panel,e2e_discord_control`. An unset, unreadable or malformed list
is unevaluable when a selected scenario needs feature evidence; it fails before
scenario actions and stops the phase. This declaration is not a runtime flag probe.

Dormant scenarios report `execution_status: dormant`, `dormant_reason` and
their feature requirements. Each skipped assertion reports `status: skipped`, `passed: null`, its
`required_feature` and reason. Executed assertions alone contribute to the
per-scenario `assertion_totals.pass`/`fail` counts; `skipped`, `unevaluable` and
`not_applicable` are separate. Legacy assertion rows containing only `passed`
remain readable. A scenario can pass with `assertion_coverage: partial`; this
means its executed checks passed, not that the gated capability was covered.

`totals.executed`, `dormant` and `unevaluable` count disjoint execution outcomes;
an execution interrupted by unavailable evidence counts as unevaluable. Legacy
`fail` includes unevaluable and required-gate failures; legacy `skipped` includes
dormant. `totals.skipped_assertions` counts only recorded skipped checks, not
checks inside scenarios that never ran. Dry runs contribute no executed passes.
The matrix forwards these totals and reports partial coverage when either dormant
scenarios or skipped assertions remain, even if all executed scenarios passed.

Every prompt send appends a `prompt_sends` row (`send_state: attempted`) before it
leaves and fills `message_id` with `send_state: acknowledged` when the response
returns; provider contact is claimed only after that acknowledgement. When the
phase deadline expires the report retains the sends and contact evidence.

Follow the [relay continuity runbook](../runbooks/post-deploy-relay-continuity-smoke.md) for the separate post-deploy restart check.

Before a destructive restart, the driver refuses to proceed if
`/api/health/detail.mailboxes` shows any foreign channel/provider with active
mailbox state, cancel token, queue depth, recovery/finalizing state,
pending Discord callback, stale thread proof, or relay stall state.

Health waits require HTTP 200 and typed evidence from the resolved channel and
provider mailbox in `/api/health/detail`. Final health assertions require idle
proof; post-restart readiness also allows a progressing target turn. Global
status, degraded reasons, and counters do not decide a single-channel result.
E-63 may declare `allowed_target_queue_depth: N` to tolerate the target's own
queue depths up to N after restart. Foreign mailbox queue depths do not
contribute to this bound. A failed `launchctl kickstart` fails the step.
Other target observations keep polling until timeout and then fail with the
last error.

`/api/health/detail.boot_incarnation` is a random id generated once per dcserver
process (the public body does not carry it). A restart step reads it before the
kickstart and passes only when health returns with a different value; an
unchanged value fails the step as `restart not observed`, and a missing value is
unevaluable before any kickstart.

After every executed scenario, the driver also asserts the tested cell's
mailbox is idle via `/api/health/detail`. It checks for `agent_turn_status=idle`,
`queue_depth=0`, `queue_holds_input=false`, no cancel token, no inflight state,
no active user message, no pending Discord callback, and no stale or stalled
relay. If the mailbox is absent, deployment preflight checks `persisted_queues`
for the same provider and channel. The post-scenario check still requires
an observed mailbox.

`assert_turn_active` is the opposite probe: the target mailbox in
`/api/health/detail` must still be busy with `active_user_message_id` equal to
one of the listed `prompt_sends` (1-based, this run's acknowledged sends), and
the provider must not yet have relayed `marker_absent`. `E-63` uses it to prove
A, B and the restart land while the HOLD turn is still running.

Control-flow steps include `cancel_turn` (POSTs
`/api/turns/<channel_id>/cancel?force=<bool>` and remains destructive-gated) and
`send_prompts_concurrent` (starts multiple prompt dispatches without the normal
per-step sleep). `wait_for_raw_discord_text` with `required: false` records the
text under `observed_notices` instead of failing when it does not arrive.

Observation assertions now include negative and edit-aware primitives:
`raw_text_absent`, `marker_absent`, `chrome_count`,
`completion_chrome_after_body`, `raw_message_count_between_markers`,
`body_not_overwritten`, and `no_suppressed_label_chrome`. The observation
window updates messages by Discord id during final re-fetches, so assertions see
the final edited body rather than only the first placeholder/chrome body.
`completion_chrome_after_body` checks ordering by default and can set
`required: true` when a scenario wants to fail on missing completion chrome.
The runner re-fetches messages to allow the panel to move. Only surviving
completion messages count towards the final order. `relay_latency_within`
measures from the first prompt and fails if no later relay body has a timestamp.
Check each [scenario](../../tests/e2e/tui_relay/scenarios/) for its budget. Raw-message
budgets count status chrome but exclude harness-sent control/prompt messages
unless a scenario opts into `include_our_send`.

`reaction_history` and `busy_injection_within` refer to an acknowledged
`send_discord_prompt` by its position, starting at one. Inspect `reaction_watch`
for the observed marks and timing. The final read must contain exactly one
allowed lifecycle mark. A forbidden mark fails the history check, and gaps
larger than `max_gap_s` leave its absence unproven. Busy injection needs `➕`
within `max_seconds` while the turn is still active. The runner reads from
the first prompt cursor to catch earlier replies edited to include `before_marker`.
A failed last read, a missing acknowledgement, a sparse read window, a full
page or a read without that cursor (marker absence unproven) or a bound that
falls inside one read gap makes the result unevaluable.

Use a fresh thread for `thread_session_started`. The runner probes before
the first Discord send and after the first answer. It needs an acknowledged
message and a new session. A pre-existing session yields `not_applicable`.

`session_host` requires exactly the expected host. The [surface probe](../../scripts/e2e/tui_relay/surface_assertions.py)
checks tmux with `has-session`. For `expect: configured`, a matching parent
writer row selects hc and requires a reachable local endpoint. Without such a
row the expectation is tmux. For hc the probe reads the target channel’s
`/api/channels/{id}/watcher-state` and checks the provider and `bound_session_id`.
For a thread, the writer lookup uses the parent and the watcher lookup uses the thread.

## Running the matrix

Running the driver against its own worker channel occupies that mailbox and can trigger nested runs.

### Releasing a verification cell

Use the same unique `RUN_ID` for the cell occupation and its thread names.
For each thread the leg opens, save the `thread-create` JSON receipt in the
leg's output directory. Use a distinct suffix for each thread.

```bash
agentdesk discord thread-create --parent-channel-id "$CELL_CHANNEL" \
    --name "$RUN_ID--probe" --json > "$LEG_OUT/probe-thread.json.tmp" &&
    mv "$LEG_OUT/probe-thread.json.tmp" "$LEG_OUT/probe-thread.json"
```

For a routine, attach a fresh definition named `$RUN_ID--<suffix>` without a
`discord_thread_id` and save the `POST /api/routines` response. After
the routine stops scheduling and its runs finish, save the authenticated
`GET /api/routines/<id>/runs` response with a limit covering all the leg's runs.
Pass both files as `--routine-receipt ATTACH_RESPONSE RUNS_RESPONSE`. The
runner reads the thread IDs pinned in `run_spec`, including failed runs with a
saved thread. Routine thread titles do not need to contain the leg ID.

At the end of the leg, record `CELL_RELEASE` through the runner. Pass one
`--receipt` per directly created thread and one `--routine-receipt` per
attached routine. Use `--no-threads` only for a leg with neither source.

```bash
python3 scripts/e2e/run_tui_relay.py cell-release \
    --cell "$CELL" --run-id "$RUN_ID" --parent-channel-id "$CELL_CHANNEL" \
    --receipt "$LEG_OUT/probe-thread.json" --event-writer "$COORD_TOOLS/ev.sh"
```

The runner validates all receipts against the leg and verifies each thread's
parent through Discord. A repeated `thread-create` can return `created: false`
for the same leg's name and thread. If Discord fails to confirm any archive,
keep the receipts and retry the same command. The release event is written
after all archives are confirmed, including threads already archived on a retry.

## Provisioning (cold start)

Initial setup uses the command-bot-backed CLI added in PR 2. The order
below matters — every step depends on the previous one being on disk in
release.

1. Confirm PR 1 and PR 2 are merged AND staged in release: `agentdesk
   discord --help` must list `category-create`, `channel-create`, and
   `thread-create`. If not, run `scripts/deploy-release.sh` first.
   `thread-create` scans active and archived threads and serializes concurrent
   invocations by parent/name. Forum and media parents require `--message`;
   pass repeatable `--tag-id <ID>` values when the parent requires or accepts
   forum tags. News parents create announcement (`NewsThread`) threads.
2. Confirm the release prompt mirror has `adk-claude-tui-e2e.prompt.md` and
   `adk-codex-tui-e2e.prompt.md` from the configured operator prompt source.
3. Provision the Discord side:

   ```bash
   scripts/setup-multi-provider-e2e.sh           # live
   scripts/setup-multi-provider-e2e.sh --dry-run # preview the CLI invocations
   ```

   The script is idempotent (list-then-create against the parent
   guild/category) and emits one JSON line per resource.
4. Paste each printed channel id into the matching `PLACEHOLDER_ADK_*`
   slot in `~/.adk/release/config/agentdesk.yaml`. Refer to
   `agentdesk.example.yaml` for the entry shape.
5. Restart dcserver so the new agents come online:

   ```bash
   agentdesk restart-dcserver
   ```
6. Use the [single-cell E-1 procedure](../../tests/e2e/tui_relay/scenarios/README.md#manual-execution)
   with the newly bound channel and its runtime root. Confirm the scenario ran
   and passed in `report.claude-hc.json`.

## Channel id lookup

After step 4, fetch ids from the running config when scripts/skills need
them:

```bash
yq '.agents[] | select(.id == "adk-claude-tui-e2e") | .channels.claude.id' \
    ~/.adk/release/config/agentdesk.yaml
```

Use the matching `adk-<provider>-tui-e2e` worker and provider binding for each hc cell.

## Health check after restart

After deploying the health separation, the release coordinator must set
`e2e_cell: true` on each dedicated cell channel's provider binding in the
release `agentdesk.yaml`, using the actual Discord channel ID. This field
applies through live configuration reload without a restart. Verify the
public `e2e_cells` summary and `/api/health/detail` during a cell run before
closing the deployment check.

During the first E2E run after a restart, record the Discord thread IDs created
by that run. While the run is active, check `/api/health` on the restarted node
and count `tui_o:<kind>:<thread_id>` entries in `degraded_reasons` for those
IDs. Expect zero. If any match, record the thread ID, reason, and time, and
check whether Discord intake or recovery has confirmed the thread's parent
since the restart. An unknown parent keeps the alarm in operational health.

## Skill

Use the `agentdesk-relay-e2e` skill for E2E debugging requests. It documents
the cell-based command shapes and the diagnostics paths to consult first.
