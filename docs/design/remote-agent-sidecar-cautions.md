# Remote agent sidecar design cautions

Decision A in #9227 calls for an independent driver on the home node. Use this brief and the [mailbox contract](../remote-agent-mailbox.md) for implementation. Keep the feature off by default. This review establishes no live service compatibility.

## Review record

| Repository and availability | Owner | SPDX from GitHub license API | Default branch and reviewed commit | Checked |
| --- | --- | --- | --- | --- |
| [xixilys/agent-relay-mcp](https://github.com/xixilys/agent-relay-mcp) exists | xixilys | MIT | main at [cc315c0452432f082e8253c0fa0edae24f8381d3](https://github.com/xixilys/agent-relay-mcp/tree/cc315c0452432f082e8253c0fa0edae24f8381d3) | 2026-12-17 |

The repository and license matched the issue. Static review found a stateless HTTP endpoint, separate access and refresh lifetimes, signed subscription callbacks with key rotation, and a separate routine path that records an attempt before sending. These observations motivate the choices below. Do not import the relay, consult its source during implementation or reproduce its internals.

Protocol references are [Streamable HTTP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), [MCP authorization](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization), [OAuth security practices](https://www.rfc-editor.org/rfc/rfc9700) and [ChatGPT MCP Events](https://developers.openai.com/plugins/build/mcp-events). Treat routine behavior as a pilot assumption until verified with the connected service.

## Design cautions

| Concern | Why it matters | Response under our contract |
| --- | --- | --- |
| Streamable HTTP | Disconnects can happen after a tool commits. A session ID can expire or be stolen. | Start with stateless JSON POST, negotiate the protocol version at initialization, validate it on subsequent calls and return 405 for unsupported GET streaming. Authenticate each call. If sessions become necessary, bind them to the principal, reinitialize after session 404 and resume only supported SSE streams with Last-Event-ID. Keep request ownership across reconnects. |
| Public HTTPS | A tunnel can expose private listeners. An arbitrary subscription URL can reach local services. | Publish only MCP and required discovery metadata. Validate Host and any Origin, restrict methods and body sizes. Require verified HTTPS callback destinations, check resolved addresses at connection time, reject private or local targets and redirects, and disable ambient proxies. Never tunnel either mailbox socket or the dashboard. |
| Local trust | Any process on the home node could impersonate a caller. A public client could try to choose a Discord destination. | Run under a dedicated account on a trusted node. Bind POST /requests to the configured numeric loopback register socket. POST /replies only to the other fixed loopback socket. Reject browser origins, unexpected hosts and extra fields. Keep Discord routing entirely in AgentDesk. Never pass provider credentials over loopback. |
| OAuth 2.1 | A valid token for another resource or account can expose another service's requests. | Use an external authorization server, authorization code with PKCE S256, exact redirect URIs and state. Advertise protected resource metadata. Validate issuer, audience for this MCP resource, signature or introspection, expiry, subject and tool scopes every time. Bind the authorized account and service at intake. Deny cross-service access even with a valid request ID. |
| Token lifetime and enrollment | Long grants outlive account access. Public registration can admit unintended clients. | Prefer pre-registered clients and leave dynamic client registration disabled unless the chosen client requires it and the operator approves IdP controls. Propose 15-minute access tokens and a 30-day maximum refresh lifetime. Have the client and IdP rotate refresh tokens, revoke on reuse and require reconnection on expiry or revocation. The sidecar resource server never holds client refresh tokens. |
| Registration and deadlines | The home worker scans every three seconds. The POST budget is at most eight seconds or the remaining time. The ten-minute clock starts before the driver sees the request. | Accept exactly request_id, service and text. Reject a disabled or unverified service with 403 before acceptance, never 408 or 503. Atomically persist the request and pending wake before 2xx. Never automatically resend /requests, including after a lost response, 408, 5xx or restart. AgentDesk owns delivery_unknown and expiry. No deadline is on the wire. Use receipt plus ten minutes only as an outer cleanup bound, stop earlier on closure and never extend it on reconnect. |
| Duplicate requests | Delivery and tool calls can race or repeat after a crash. | Key the durable record by private request_id. Compare service and a keyed text digest. A matching repeat returns the prior acknowledgement without another wake. Reject mismatches. Persist one final intent atomically before sending it. Keep minimal deduplication records beyond the retry window. |
| Reply uncertainty | A timeout can hide a committed answer. A second final can contradict the first. | Serialize callbacks per request. Treat 204 as committed or already accepted. Retry only the identical /replies body after transport loss or 503 with bounded backoff within the local budget. Stop on 400, 403, 404, 409 or 410. Surface conflicts and unknown outcomes separately. Suppress identical progress and stop progress after final. Never claim Discord display from a 204. |
| Data retention | Payloads, request IDs, callback URLs and authorization headers can leak through errors, traces and tunnel logs. | Log only service, operation, result class and timing. Disable body capture and redact URLs and headers throughout. Store signing and routine secrets in an OS secret store, encrypt pending bodies with a separate key, restrict file access and purge bodies on settlement or expiry. |

## Wake paths

Dot and GrokBot receive an opaque reference scoped to the account and retrieve text through MCP. Pickle receives the marked question as a CLI argument. A successful wake acknowledges transport only. Never choose another service or a second wake path after uncertainty.

| Service | Configuration and verification | Why the wake can fail | Driver response and acceptance test |
| --- | --- | --- | --- |
| Dot | Code present, off by default, live behavior unverified. Requires a verified event subscription. | ChatGPT must discover the event and subscribe. An open HTTP connection does not create a subscription. Callback verification, expiry, rotation or workspace policy can interrupt delivery. | Advertise Events and support list, subscribe and unsubscribe. Verify the callback challenge before enabling delivery. Persist account, filter, callback, secret reference, expiry and cursor. Sign deliveries using Standard Webhooks. Refresh before expiry through client renewal. Test rotation, duplicate event IDs, expired grants and unsubscribe. Stop stale deliveries. For 5xx or timeout, retry the same event ID at most twice (1s, 4s), only before closure, lease expiry and the local deadline. After 401, 429 or timeout send one deduplicated progress notice, never a synthetic final. |
| GrokBot | Code present, off by default, live behavior unverified. Set all of `ADK_MAILBOX_GROK_URL`, `ADK_MAILBOX_GROK_KEY`, `ADK_MAILBOX_GROK_OWNER` and `ADK_MAILBOX_GROK_CLIENT_ID`. | A configured routine webhook can be disabled, rotated, rate limited or accepted without starting work. A timeout leaves execution uncertain. | Without its configuration return 403 before accepting a request. Pin one routine and credential per account. Record the attempt durably before a single outbound POST. Test 401, 429, timeout and success without a tool read. A 401 or 403 blocks the key across URL changes. Require a distinct MCP client and check `client_id` with the subject on every call. Test cross-service reads, writes and event subscriptions. |
| Pickle | Code present, off by default, live behavior unverified. Both `ADK_MAILBOX_PICKLE_BIN` and `ADK_MAILBOX_PICKLE_HOME` must be absolute. | There is no official API. The unofficial OhEasy CLI can lose its session, break without notice or lead to account restriction. Its replies carry no request ID. | Without its configuration return 403 without contacting Dot. Record the attempt before a single `send`, resume only `wait` after restart, accept only replies that repeat the request marker, and never answer approval cards. |
| Muse | No driver, disabled, live behavior unverified. | Routine and tool access are unverified. | Keep disabled. Test that an unlinked account cannot read another service's request or trigger its routine. |

## Clean-room implementation brief

Recommend a separate directory inside this repository with its own package, lockfile, tests and deployment. This keeps contract review together while isolating dependencies and credentials from the application. Use TypeScript on a supported Node.js LTS release with a maintained MCP SDK. Verify Events support separately. Keep the sidecar out of the application build and process.

1. Load a fixed service-to-account map and secret references. Validate both local sockets and enabled wake mechanisms before accepting traffic.
2. Implement the private registration listener and a transactional local store for pending bodies, ownership, wake attempts, subscription leases and reply receipts. Recover pending work after restart without repeating uncertain routine attempts. Use no AgentDesk database access.
3. Implement a separate HTTPS-facing MCP resource with authorization middleware and the three tools below. Resolve every reference against the authenticated account before revealing existence. Reject extra arguments and treat user text as untrusted data.
4. Add the Dot subscription sender first, then the GrokBot routine sender. Keep the reply sender independent of wake delivery. Exercise both with mock HTTPS receivers and a fake loopback mailbox before connecting accounts.

| Proposed tool | Inputs | Result and local effect |
| --- | --- | --- |
| read_request | request_id | Return the authorized open request's text and service. Repeated reads leave it open. |
| report_progress | request_id, text | Submit kind progress. Return accepted, pending or a sanitized error. |
| reply | request_id, text | Submit kind final. Return the stored outcome for an identical replay and reject conflicting text. |

Both writes require nonblank text of at most 1,600 UTF-16 units. Test boundary lengths with supplementary characters, concurrent finals, a lost 204 across restart, and a progress call racing closure. Neither write accepts a channel, bot, URL or service override.

## Environment and failure checks

| Dependency | Expected behavior | Test stimulus |
| --- | --- | --- |
| Environment inheritance | OhEasy receives only `HOME`, `PATH`, `OHEASY_HOME`, `OHEASY_NO_DOWNLOAD=1` and `OHEASY_WAIT_CAP`. | Inspect the fake CLI environment and SQLite for credentials and the routine URL. Exercise HTTP with proxy variables set. |
| Temporary directory | Pending mailbox bodies stay encrypted in its durable directory. OhEasy retains a plaintext ledger in its private home. | Start with an unwritable temporary directory and restart with an empty one. Verify recovery from the private data directory and check `status --to pickle` with distinct homes. |
| Register endpoint | AgentDesk handles refusal or uncertainty once. | Remove the listener, then separately drop the acknowledgement after commit. Observe no second registration. |
| Reply endpoint | Preserve pending identical replies within budget. | Disconnect after commit, restore and verify a single final. Return 503 on the first Pickle part, restart and check 204 before each subsequent part. A 400 must stop the sequence. |
| CLI links | No application CLI or terminal dependency. Only the optional Pickle path runs a configured absolute binary. | Remove CLI links from PATH and exercise HTTP. A missing Pickle executable must produce one uncertainty notice without repeating `send`. |
| Process lifetime | Restart preserves ownership and fences ambiguous sends. | Kill the driver during the POST and `send`. Stop it during `wait` and resume only the wait. Check that a pending approval triggers one notice and no automatic answer. |
| Non-target turns | Only allowed ordinary human text in a bound guild text channel enters the mailbox. | Try bot, webhook, thread, attachment, referenced message, wrong ingress bot and unbound channel. Expect no registration. |
| Authorization and tunnel | Deny access on verification failures. | Try a wrong audience, expired token, loopback callback and public requests to both private paths. Verify no text disclosure or local forwarding. |

## Operator decisions before live use

- Confirm Tailscale Funnel or Cloudflare Tunnel, public hostname, TLS termination, route restrictions and logging policy.
- Confirm the OAuth IdP, resource URI, client registration method, grants, lifetimes, redirect URIs and revocation procedure.
- Approve each external account link, service mapping, secret storage and wake permission. Verify one Dot channel first, then GrokBot with Dot still bound, then Pickle and Muse separately. Confirm an actual read and final in each pilot before enabling wider use.
