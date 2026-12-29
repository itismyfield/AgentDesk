# Multimachine failover

Two hosts can share one AgentDesk PostgreSQL database. Each Discord bot
has its own gateway lease. Check each bot separately during failover.

## Prerequisites

1. **Single shared `agentdesk` Postgres database**, reachable from both hosts.
   Both `dcserver` instances must point at the same `host:port/dbname` in
   `~/.adk/release/config/agentdesk.yaml` under the `database:` block (see the
   "Operational database routing" row of [`docs/source-of-truth.md`](source-of-truth.md)).
2. **`agentdesk.yaml` parity** between the two hosts. The discord bindings,
   agent roster, and MCP declarations must match — bot tokens are hashed into
   the singleton lease key, so any drift will cause both hosts to think they are
   running different bots and both will run gateways for whichever side is
   misconfigured.
   A cluster deploy copies `agents`, `session_hosts`, `agy_acp`, and `discord`
   from the deploying node to each peer, which checks the merged file with its
   newly staged binary and applies it before restarting. A guide-only deploy
   does not copy them. When
   `config/deploy-builder.txt` names a host, only that host's file is copied.
   Secrets, every other section, and the peer's own Herdr endpoints stay as they
   are on the peer. The previous file is kept beside it as
   `agentdesk.yaml.pre-sync-<UTC time>`; to undo a sync, copy it back and restart.
   Comments inside the four copied sections are not kept. Set bot tokens and
   `mcp_servers` on each node by hand.
3. **`dcserver` installed on each machine** through the canonical deploy flow
   (`scripts/deploy-release.sh`). Each host runs its own LaunchAgent; the
   release plist is generated with `agentdesk emit-launchd-plist`.
4. **System clocks loosely in sync** (NTP). Advisory locks are immune to skew
   (see [Clock-skew note](#clock-skew-note)), but operators reading log
   timestamps across machines need them to align within a few seconds.

## Bring-up sequence

1. Promote the same release binary to both hosts (`scripts/deploy-release.sh`).
2. Start the active host first:

   ```bash
   launchctl bootout gui/$(id -u)/com.agentdesk.release 2>/dev/null
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.agentdesk.release.plist
   ```

3. Confirm the active host has acquired the gateway lease for every configured
   bot token (see [Health checks](#health-checks)).
4. Start the standby host the same way. Check which host holds each lease
   after both have connected.

## Gateway preference

With clustering enabled, set `cluster.gateway_preferred_instance_id` to the
instance ID of the node that should run the Discord gateways. When that
node comes back online and requests a gateway, the current holder can
release the lease so the preferred node can take over. This setting applies
to gateways. Policy ticks and GitHub sync use separate locks.

## Failover playbook

### Active dcserver killed (graceful or kill -9)

1. Active host's `dcserver` exits (`launchctl bootout`, `kill -9`, or crash).
2. PostgreSQL closes its session, which releases every advisory lock the
   active host was holding (gateway leases plus singletons).
3. The standby can acquire a released lease on its next attempt.
4. Verify the handover with the [health checks](#health-checks).

### Network drop on the active host

PostgreSQL can keep the old session alive until it detects the lost
connection. During this time the standby may still see the lease as held.
Check the database TCP keepalive settings if detection takes too long.
Once the original host reconnects, check the leases again because
[gateway preference](#gateway-preference) can move them back.

## Rollback to single-machine

1. Stop the standby host first:

   ```bash
   launchctl bootout gui/$(id -u)/com.agentdesk.release
   ```

2. The standby releases all leases on disconnect; the active host continues
   to hold any leases it already had. No additional cleanup is required.
3. Optionally disable the standby's LaunchAgent so it does not auto-restart:
   `launchctl disable gui/$(id -u)/com.agentdesk.release`.

If the standby has taken over and should remain active, check gateway
preference before restarting the original host.

## Clock-skew note

PostgreSQL releases advisory locks when the owning session ends.
Clock differences between hosts can still make their logs appear out of order.
Keep NTP enabled on both hosts.

## Health checks

Check the `GATEWAY-LEASE` messages in both server logs. For each bot, look
for `acquired singleton lease` on the new holder. A node that logs
`standing by without a singleton lease` has not taken over that gateway.
Check for new messages after a reconnect or a handover.

The `[policy-tick]` and `[github-sync]` debug logs report
`skipped: advisory lock held elsewhere` when another process holds
the corresponding job lock.

## Known limitations

- **Active-host loss may lose in-flight relay work.** The writer's O store,
  pending queues, mailbox handles, parser buffers, and terminal sessions are
  host-local. Check unfinished work after a handover. See
  [`relay-live-state-taxonomy.md`](relay-live-state-taxonomy.md).
- **Single shared Postgres is a SPOF.** This guide only covers `dcserver`
  redundancy; database HA is out of scope.
- **Standby idle resource use is non-zero.** Even when fenced off, the
  standby maintains a Postgres pool and runs probe loops. Monitor connection
  count if your Postgres has tight `max_connections`.
