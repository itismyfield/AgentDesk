# Post-Deploy Relay Continuity Smoke

## Automatic post-deploy smoke

Before deployment, select hc on both dedicated TUI workers. Check the
[automatic smoke contract](../../tests/e2e/tui_relay/scenarios/README.md#automatic-post-deploy-smoke-is-a-subset)
for the scenarios, quota checks and skip handling. If the engine check fails
after `/terminal`, inspect the worker's `tui_o_writer_readiness` row and local
endpoint in `/api/health/detail`. Investigate repeated occupancy skips using
[the skip counter](../../scripts/e2e/post_deploy_skip_streak.py) and the
[turn summary](../../scripts/e2e/post_deploy_smoke.sh) before retrying.

## Deployment health exceptions

For a coordinator-approved degraded cause, set `AGENTDESK_DEPLOY_ALLOW_DEGRADED="tui_o:schema_blocked:${APPROVED_CHANNEL_ID}"` for that deploy with the approved numeric channel ID in `APPROVED_CHANNEL_ID`. The nonempty ERE (no commas or line breaks) must match each waived reason in full. It applies to local and peer deploy verdicts, logs the additional waived reasons or `none`, and leaves server, DB, dashboard, unhealthy, and rollback checks unchanged. The obsolete `--skip-health` and `--skip-review` flags are rejected.

## Offline Checks

These modes are CI-safe and do not require Discord credentials:

```bash
python3 scripts/e2e/post_deploy_relay_continuity.py --self-check
python3 scripts/e2e/post_deploy_relay_continuity.py --fixture pass
python3 scripts/e2e/post_deploy_relay_continuity.py --fixture relay-missing
python3 scripts/e2e/post_deploy_relay_continuity.py --fixture bad-state
```

`relay-missing` and `bad-state` are expected to fail. They validate that the
smoke distinguishes local output from Discord relay continuity and catches
ownerless inflight, relay-dead, stale proof, and orphaned target states.

Offline checks report `agent_mode: none` and `real_provider_contacted: false`.
They are fixtures only; they must never satisfy a required live relay gate.

## Live Dry Run

Use dry run before a release deploy to validate config, channel id lookup, and
the exact command that will be delegated to the TUI relay driver:

```bash
python3 scripts/e2e/post_deploy_relay_continuity.py \
  --cell claude-hc --isolated-server \
  --dry-run \
  --deploy-command 'AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 scripts/deploy-release.sh'
```

The wrapper resolves the worker channel for `claude-hc` or `codex-hc` from
`~/.adk/release/config/agentdesk.yaml` unless `--channel-id` is supplied.
Dry run declares the planned live lane but reports `agent_mode_actual: none` and
`real_provider_contacted: false`; it verifies wiring without contacting the TUI
provider.

## Live Smoke

Use a dedicated, isolated E2E server. The wrapper enables destructive steps
and restarts the release target. Confirm that the dry run selected the intended
worker channel and deployment command before running it live.

```bash
python3 scripts/e2e/post_deploy_relay_continuity.py \
  --cell claude-hc --isolated-server \
  --confirm-live \
  --deploy-command 'AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 scripts/deploy-release.sh'
```

For Codex coverage, use `--cell codex-hc` in both commands.

The wrapper runs `scripts/e2e/run_tui_relay.py` with scenarios `E-9,E-19`,
`--restart-target-override release`, and a generated restart wrapper around the
deploy command. Evidence lands under `out/e2e/post_deploy_relay_continuity/`
with both the cell report and `post_deploy_relay_continuity.summary.json`.

## Pass Criteria

Inspect the cell report and [wrapper verdict](../../scripts/e2e/post_deploy_relay_continuity.py).
Both required scenarios must pass in `real_live` mode with provider contact,
no wait timeouts and idle evidence.

- E-9 sees the stream before restart and its tail in Discord afterwards.
- Both runs must show a changed dcserver boot incarnation and unchanged
  provider session ID, hc terminal address and `adk_op` label for the target
  channel. E-19 also checks recall in the first reply after restart.
- The target mailbox drains to idle with no cancel token, queue, stale thread
  proof, relay-dead state, desync, or orphaned callback target.
- The wrapped driver exits cleanly and reports zero failed scenarios.

During the first post-deploy validation, save the continuity reports and run
E-22, E-53, E-54 and E-63 on `claude-hc` in the dedicated live E2E
environment with the same policy. Record a PASS for each of E-9, E-19, E-53,
E-54 and E-63, and no duplicate marker for E-22. Include the outcomes and report
paths in the release evidence.

The existing E2E driver refuses destructive restart steps when unrelated live
turns are active outside the tested E2E cell. Preserving the live session is the
invariant under test.
