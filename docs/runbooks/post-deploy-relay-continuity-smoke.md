# Post-Deploy Relay Continuity Smoke

## Automatic post-deploy smoke

Deployment runs `claude-hc` (E-1 and E-50) and `codex-hc` (E-51) on the existing
`adk-claude-tui-e2e` and `adk-codex-tui-e2e` channels. Move both to hc before
deployment. If the server reports a different engine after `/terminal`, the check fails with
`채널의 엔진이 hc 가 아님`. A foreign owner or test lease produces `skipped`
and a channel occupancy reason on the turn summary line. The second consecutive
skip alerts for E-50 and E-51. The third fails the affected smoke check, including E-1.

E-50 and E-51 require one provider reply per prompt. The session evidence API
must report the same native session for the first two replies and a different
one after the acknowledged `!clear`. Herdr pane and nonce checks apply only
to manual restart testing because hc exposes native session identity.
See the [scenario execution contract](../../tests/e2e/tui_relay/scenarios/README.md)
for the gates and Antigravity quota handling.

## Manual Herdr restart smoke

For #3729, run `E-9,E-19` on an isolated Herdr server. These checks prove that
the pane and execution nonce survive the restart, dcserver reconnects and
post-restart output reaches Discord.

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
  --cell claude-herdr \
  --dry-run \
  --deploy-command 'AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 scripts/deploy-release.sh'
```

The script resolves the cell's worker agent channel id (`claude-herdr`:
`adk-claude-tui-e2e`) from
`~/.adk/release/config/agentdesk.yaml` unless `--channel-id` is supplied.
Dry run declares the planned live lane but reports `agent_mode_actual: none` and
`real_provider_contacted: false`; it verifies wiring without contacting the TUI
provider.

## Agent Mode Contract

The live smoke is an explicit `agent_mode: real_live` scenario. The summary and
wrapped TUI relay report must include the requested lane, observed lane, cell
identity, provider identity, `real_provider_contacted`, and failure attribution.
The wrapper rejects live success unless both `E-9` and `E-19` report
`agent_mode: real_live` and `real_provider_contacted: true`.

## Live Smoke

Run this only against the dedicated Herdr E2E worker channels on an isolated
Herdr server.

```bash
python3 scripts/e2e/post_deploy_relay_continuity.py \
  --cell claude-herdr \
  --herdr-endpoint "$E2E_HERDR_ENDPOINT" \
  --herdr-isolated-server \
  --confirm-live \
  --deploy-command 'AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 scripts/deploy-release.sh'
```

For Codex coverage, use `--cell codex-herdr`.

The wrapper runs `scripts/e2e/run_tui_relay.py` with scenarios `E-9,E-19`,
`--restart-target-override release`, and a generated restart wrapper around the
deploy command. Evidence lands under `out/e2e/post_deploy_relay_continuity/`
with both the cell report and `post_deploy_relay_continuity.summary.json`.

## Pass Criteria

The smoke passes only when all of these are true:

- `E-9` sees a pre-restart stream marker and a post-restart Discord tail marker.
- `E-19` records the same Herdr pane ID and execution nonce across the restart
  boundary.
- The post-restart prompt relays to Discord.
- The target mailbox drains to idle with no cancel token, queue, stale thread
  proof, relay-dead state, desync, or orphaned callback target.
- The wrapped driver exits cleanly and reports zero failed scenarios.

During the first post-deploy validation, save the continuity reports and run
E-22, E-53, E-54 and E-63 on `claude-herdr` in the dedicated live E2E
environment with the same policy. Record a PASS for each of E-9, E-19, E-53,
E-54 and E-63, and no duplicate marker for E-22. Include the outcomes and report
paths in the release evidence.

The existing E2E driver refuses destructive restart steps when unrelated live
turns are active outside the tested E2E cell. Preserving the live session is the
invariant under test.
