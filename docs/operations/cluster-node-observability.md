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
`tmux` is an optional Unix capability, not a requirement for native process work.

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
Otherwise it uses the first tailnet IP or `.ts.net` name listed in the shared
database's `listen_addresses`, with that server's port. Without either, including
for wildcards such as `*`, the guide reports `postgres_target_unavailable`
instead of guessing. The database device must also accept the authorized runners
in `pg_hba.conf`. The guide returns no credentials. The registered hub
advertisement must match the hub API origin (`cluster.api_base_url`, or
`AGENTDESK_CLUSTER_API_BASE_URL` if unset), or the operator's trusted origin when
the guide is opened on another node.

1. Connect the new device to the same tailnet and install its native AgentDesk
   release. Set up its own HTTPS address using private Tailscale Serve, not
   Funnel. Enter the unused runner ID and that address in the guide.
2. On the new device only, provision `DATABASE_URL` for the shared PG target
   and `AGENTDESK_TOKEN` for Discord REST from your local credential store, such
   as `agent-op`. Provision provider credentials there too. Do not paste any
   credential into the dashboard or command line.
3. Run the generated `agentdesk cluster join` command on that device. It checks
   the local PG target, online hub and unused ID, refuses to overwrite existing
   configuration, and starts a runner. Normal startup and heartbeat register
   it in `GET /api/cluster/nodes`; the guide makes no registration call.
4. Review the forwarding draft and apply the runner's exact trusted origin on
   the hub if approved. Joining sets the hub's draft origin on the runner only;
   the runner's advertisement is not authorization to forward to it. Use
   **Recheck CLI & credentials** to inspect the new device.

The guide and recheck use the standard socket, browser and dashboard auth
boundary. Tokenless remote use requires strict peer and browser filtering.
Private same-host Tailscale Serve must preserve the known `.ts.net` Host.
Forwarded header values do not establish trust. Public exposure requires
authentication and must not share the tokenless trusted listener.

## Backend-neutral output and cancellation

The Ops page polls node and shared session-owner data every five seconds. It
disables control when node data is stale, the peer is offline, or forwarding
verification is unavailable. The last displayed output remains visibly a
previous capture when a refresh fails. Browser credentials use the common
dashboard authentication and cache invalidation path.

`GET /api/sessions/{numeric_id}/output?lines=100` resolves the authoritative
session owner and uses the existing forwarding/fencing path. The old
`/tmux-output` endpoint is retained as an alias. Responses include `backend`,
`output_format`, `available`, `alive`, `unavailable_reason`, `captured_at_ms` and
`truncated`, alongside the existing session metadata and `recent_output`.

- Native process output is JSONL read from the file handle bound when the
  provider wrapper was created. The API accepts no file path and never reopens
  a replacement path. Captures are limited to 256 KiB and 2,000 lines.
- Unix tmux output uses the existing pane capture adapter and reports terminal
  text. Native process sessions are checked first on every OS.
- An unattached process after restart reports `session_output_not_attached`.
  Provider-native conversation resume and reattaching a live child process are
  separate capabilities. An empty tmux response is not fabricated on Windows.
- Stop uses the existing owner-fenced `POST /api/sessions/{session_key}/force-kill`
  with `retry:false` after an inline confirmation. An output read cannot cancel
  or transfer ownership.

The node panel labels `active_dispatch_count` as dispatch deliveries in progress.
It does not present that counter as the number of executing provider turns or
available execution slots.

## CLI force-kill and the registered boot

The dashboard and API clients keep the JSON contract at
`POST /api/sessions/{session_key}/force-kill`. A normal operator request follows
the existing owner fence, host authorization and retry policy.

The CLI sends `application/vnd.agentdesk.force-kill.v1` to the loopback Full
server and waits up to 120 seconds. A Full boot creates an Ed25519 key in
memory. The worker registration publishes the verification key under
`running_build.force_kill_v1.full_key` alongside `boot_id`. A receiving Runner
advertises `receive` with a null key. A probe, a profile change in live
configuration or a shared server token cannot turn a Runner into an issuer.
A capability refresh preserves the registered boot. A replacement boot
invalidates earlier signatures and requests addressed to the earlier owner.

Remote CLI requests use `application/vnd.agentdesk.force-kill.forward.v1`
with the existing trusted origin, Bearer and owner headers. The signed scope
covers the operation, both boots, issuer, owner, canonical primary, row ID,
active nonce, dispatch, options, issuance time and one-use request ID.
The forwarding deadline is ten seconds. The receiver keeps consumed IDs
through expiry. An older receiver cannot decode either media type with its
JSON extractor. Check the current registration on both ends when forwarding
is refused. Never retry by translating a CLI request to operator JSON.

A CLI request requires a confirmed active legacy execution. A hosted Herdr
session or a changed execution returns 409 without a stop or retry. If the
response is lost, inspect current session and dispatch status through the API
before taking any further action. Deploy supporting receivers first and
confirm that the earlier candidate CLI using a JSON selector is absent.
