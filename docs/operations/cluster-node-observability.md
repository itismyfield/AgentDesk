# Cluster execution evidence and central session control

Use one native AgentDesk artifact per OS/CPU target. Runtime roles select the
modules that start; a runner does not need a separate executable or scheduler.
See [execution only mode](worker-runtime-profile.md), [display terminology](node-terminology.md), and
[remote dashboard authentication](remote-dashboard-auth.md).

## Evidence and freshness

`GET /api/cluster/nodes` separates these signals:

| Signal | Evidence | Meaning |
| --- | --- | --- |
| `status` | PostgreSQL node heartbeat/lease | The node is recently online |
| `capabilities.execution_readiness` | Local execution probe | OS/architecture, CLI, credential metadata, logical repositories, tools and available backends |
| `execution_readiness.providers` | Fresh local evidence plus intake progress | Provider admission eligibility and explicit blocking reasons |
| `forwarding_diagnostics.configured` | Operator-owned trusted origin configuration | The hub has an explicit target origin |
| `forwarding_diagnostics.trust_validated` | Existing trusted-target validator | Advertisement agrees with allowed origin, address and transport rules |
| `forwarding_diagnostics.reachability_verified` | Authenticated request and matching node identity | The expected peer responded through that trusted target |

Local probes run sequentially every 30 seconds after the preceding probe ends.
Their evidence expires after 120 seconds, measured from collection start.
Heartbeats publish the existing timestamp and never extend it. An intake poller
records progress only after a successful claim query, including an empty queue;
its evidence expires after 30 seconds. A stalled or failed poller cannot renew
that evidence from the heartbeat task.

Provider version probes reuse the provider runtime's bounded `--version` check.
Credential fields are booleans for default and named local profiles. Neither
credential presence nor a CLI version proves remote authentication or quota;
both remain explicitly unverified. No paid model call runs on each heartbeat.
Diagnostics do not publish credentials or their hashes.

Repository evidence uses configured logical repository IDs and the existing
local resolver/origin check. A Windows path is never interpreted as a Mac path.
Extra executable names may be listed in `cluster.capabilities.tools`; only
simple executable names are probed, with a maximum of 32 configured tools.
The readiness probe advertises only the `process` backend. Extra tools do not add backends.

Forwarding checks use the existing pinned `trusted_target` transport, including
its redirect/proxy/address protections and explicit consent for private HTTP.
They run with at most four concurrent requests, a three-second overall deadline
per peer and a two-second HTTP deadline. Results expire after 45 seconds; a
failed registry refresh does not refresh them. The protected
`GET /api/internal/node-probe` returns a protocol version and actual instance ID.
A response from a different node or an authentication failure is not success.

Legacy nodes without `execution_readiness_version` retain their pre-upgrade
admission contract. Updated nodes advertise the version before their first
probe and refuse new remote work until the required evidence is available.
Existing session ownership is retained when a probe fails: failure does not
authorize creating the same session on another node or killing an active turn.

## Recheck CLI and credentials

In **Execution devices**, choose **Recheck CLI & credentials** on one card.
The dashboard uses its existing authenticated session for
`POST /api/cluster/nodes/{id}/probe`. Send no body or query parameters. The
optional `x-agentdesk-probe-boot` header fences the card to its displayed boot.
The hub looks up the exact registered online ID; a caller cannot supply an
origin, command, or provider credential. It checks the registration again
before returning the result.

Local requests join the periodic collector. Remote requests use the same
pinned origin and authentication as reachability, but only
`POST /api/internal/node-probe/readiness` requests collection. Loopback or the
configured Bearer proof is required; with no server token, a direct tailnet
peer can use this exact POST without manual token entry. The owner header,
current boot and protocol 2 must match. The caller verifies the response's
instance ID, boot, one-use request ID, protocol, 4 KiB limit and timestamps.
A successful protocol 1 GET never starts or substitutes for a recheck.

The no-store result contains `observed_at_ms`, `expires_at_ms` and a
`providers` map. Each entry has `cli_installed`, `cli_usable`, numeric
`version` or null, `credential_present` (null if there is no credential
detector) and `failure`. Check installation for `cli_missing`, CLI health
for `cli_unavailable` or `cli_timeout`, and sign in on the target for
`credentials_missing`. Local profile metadata is not an account login test.
No CLI output, local paths, profile names or credentials are returned.

Concurrent requests share one collection per process even if a waiter goes
away. The collector has ten seconds, the internal exchange eleven, the
dashboard API twelve and the browser thirteen. Failure never refreshes
old timestamps. The next heartbeat carries a successful snapshot; until
then an older listing cannot replace the card's newer result. A recheck
does not grant admission, change capacity, or enable session controls.

| Error code | Action |
| --- | --- |
| `invalid_request`, `node_unregistered`, `identity_mismatch` | Refresh the node list and check the registered boot. |
| `node_offline`, `timeout`, `unavailable` | Check heartbeat and connectivity, then retry. |
| `untrusted_target`, `auth_failed` | Check the configured trusted origin and node authentication. |
| `unsupported`, `invalid_response` | Check that both nodes run compatible server versions. |
| `evidence_stale` | Check clocks and wait for a new sample. |

## Adding a device

In **Execution devices**, select **+ Add device**. The guide fetches the online
hub's ID and validated Tailnet origin. The join command uses the hub's own
PostgreSQL host and port when they are not loopback, unspecified or a socket.
Otherwise it uses an explicit tailnet address in `listen_addresses`, with the
server's port. If the database listens only on loopback, or on an IPv4 wildcard
that names no address, the hub suggests a loopback tunnel starting at port 15433.
Before opening it, run the guide's PowerShell or Perl command **on the new device**.
Enter the result in **Local port on the new device**. Leaving it blank uses 15433.
The guide applies that port to SSH, `cluster join` and Windows automatic startup.
The remote database address and port stay unchanged. The check does not reserve
the port. Give Windows and WSL different local ports even if one is offline.
If you reload the page while the tunnel is open, enter its existing port again.
The SSH alias stays a placeholder for the operator. Without any of these it
reports `postgres_target_unavailable`. Do not change a loopback-only database
into a network listener.

`cluster join` accepts a loopback host only with `--pg-tunnel`, and that flag
accepts nothing else. On either path it reads the registry behind the connection
and refuses a database where the requested hub is not the single online hub at
the requested origin. The registered hub
advertisement must match the hub API origin (`cluster.api_base_url`, or
`AGENTDESK_CLUSTER_API_BASE_URL` if unset), or the operator's trusted origin when
viewed from another node.

1. Connect the new device to the same approved tailnet. To prepare the runner's
   private HTTPS origin, check `tailscale serve status` first. Only on an approved
   unused HTTPS port, configure `tailscale serve --bg --https=<approved-port> <local-server-port>`
   for the AgentDesk HTTP listener. Replace the placeholders with the approved
   local values. If 443 is already in use, keep its existing route and choose an
   approved unused HTTPS port. Follow the [official Serve CLI guide](https://tailscale.com/docs/reference/tailscale-cli/serve),
   including the tailnet HTTPS and access-policy requirements. Never use Funnel
   or expose the PostgreSQL port. Enter the unused runner ID and the returned
   HTTPS origin in the guide, without removing its port if nondefault.
2. On the new device, place the three approved bot credential files in the
   runtime root: `credential/claude_bot_token`, `credential/codex_bot_token` and
   `credential/antigravity_bot_token`. Join never copies them. It stops and lists
   every file that is missing, empty, unreadable or shared between bots. For a
   tunnel, open the SSH command from the guide; SSH handles authentication. A
   tunnel join refuses to run while `DATABASE_URL` or `AGENTDESK_TOKEN` is set.
   For a direct database, provision `DATABASE_URL` locally, also for later
   starts. A direct join with `AGENTDESK_TOKEN` starts that one bot instead and
   does not need the files. Do not paste credentials into the dashboard or command line. See the
   [Windows join steps](../onboarding.md#windows-acp-and-runner-join).
3. Run the generated command. It checks the local PG target, online hub and
   unused ID, refuses to overwrite existing configuration, and starts a runner
   with the bots from step 2. The saved configuration has `role: runner`, the
   three bot entries, agy enabled, `pool_max: 8` and `foreground_reserve: 2`.
   Normal startup and heartbeat register it in `GET /api/cluster/nodes`; the
   guide does not register a device or authorize an agent assignment.
4. Review the forwarding draft. On **every computer that can become the gateway**
   (`runtime_profile: full`), including standbys, add the runner's approved
   HTTPS origin to `cluster.nodes.<runner-id>.trusted_forward_origin`. Keep the
   other entries. Restart each computer's AgentDesk instance in turn using its
   normal safe procedure. Verify the trusted target on each and check runner
   readiness before assigning a test channel.
   Joining sets the hub's draft origin on the runner only; the advertisement
   itself does not authorize forwarding. Use **Recheck CLI & credentials** to
   inspect the new device. Before starting persistent workers, budget the sum
   of all nodes' `database.pool_max` values against the shared PostgreSQL limit
   and the foreground/background needs; agree on a lower local pool size if
   necessary and keep its foreground reserve below the pool maximum.

The guide and recheck use the standard socket, browser and dashboard auth
boundary. Tokenless remote use requires strict peer and browser filtering.
Private same-host Tailscale Serve must preserve the known `.ts.net` Host.
Forwarded header values do not establish trust. Public exposure requires
authentication and must not share the tokenless trusted listener.

## Session control

The Ops page polls node and shared session-owner data every five seconds. It
disables control when node data is stale, the peer is offline, or forwarding
verification is unavailable. Browser credentials use the common
dashboard authentication and cache invalidation path.

Stop uses the owner-fenced `POST /api/sessions/{session_key}/force-kill` with
`retry:false` after an inline confirmation. AgentDesk does not read terminal
screens, so no API returns session output.

## Stopping a session

The dashboard and authenticated API clients use `POST /api/sessions/{session_key}/force-kill`
with the confirmed session key. The server applies its owner fence, host authorization and
retry policy. Use `retry: false` to stop without re-enqueuing. After an unconfirmed response,
inspect the session and dispatch before taking another action; do not retry automatically.
