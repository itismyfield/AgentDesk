# Remote agent mailbox

Disabled by default. The application owns the Discord request, deadline and replies, not provider credentials or an Internet-facing mailbox. Installations must supply a separately reviewed driver on the home node before enabling a binding. Bindings are opt-in. See the service table for live verification.

## Configuration

Use a new guild text channel with no local role, session, host, O writer or queued input. Multiple bindings can share the mailbox. Each Discord channel ID may appear only once across all services. Restart to apply changes. The home node is the cluster instance ID, or `single-node` outside a cluster. Keep the two addresses stable while requests are pending.

```yaml
discord:
  bots:
    pilot_reply: {}
remote_agents:
  bindings:
    - channel_id: 123456789
      ingress_bot_user_id: 987654321
      reply_bot: pilot_reply
      service: pilot
  mailbox:
    home_node: single-node
    register: "127.0.0.1:43101"
    replies: "127.0.0.1:43102"
```

Each binding names a dedicated provider-less reply slot in `discord.bots`, separate from any agent gateway. Supply its token in `credential/<slot>_bot_token`; it needs no gateway connection or agent session. If the name is blank, the slot is absent or already used by a provider or agent gateway, or the credential file is unavailable, startup logs the reason. Only that binding stops accepting requests, and its channel still cannot feed a local agent.

Only the selected ingress bot accepts plain text. The owner and allowed users may write as humans. As in ordinary channels, command-bot and explicitly allowed bot messages must pass the turn-message filters. The ingress bot itself, this binding's reply bot, the notify bot (even if listed), and other unapproved bots cannot start remote work. Webhooks, threads, attachments and referenced messages never start remote work. The request is committed before local deduplication. After rebinding, the shared database still owns each original Discord message ID, including IDs first seen on another node after boot.

A remote binding is not a local agent ID. `agentdesk send-to-agent --to <id>` and the role-based Discord send endpoint resolve local agents; neither can start remote work. A service name is an unknown agent (404). An agent whose channel is a remote channel without a local role is refused (403, `channel not in role-map`). Adding a local role lets the post through, but the remote gate then ignores every message in that channel. Multiple channels can use the same service.

## Private HTTP boundary

Both addresses must be distinct numeric loopback sockets with nonzero ports. The home node binds a dedicated listener, not the dashboard server. No public reverse proxy or forwarding is supported. Do not share the home machine with untrusted processes: loopback limits network reachability, not the identity of another local process. Treat each random request ID as private. Do not log payloads.

| Direction | JSON POST | Result |
| --- | --- | --- |
| AgentDesk to driver, `/requests` | `{"request_id":"<uuid>","service":"pilot","text":"question"}` | Any 2xx acknowledges registration. A connection refusal or explicit 4xx except 408 fails registration. No redirects, proxy lookup or HTTP retries. |
| Driver to AgentDesk, `/replies` | `{"request_id":"<uuid>","kind":"progress","text":"working"}` or kind `final` | 204 confirms a committed or already accepted reply. Retry an identical reply after a lost response. 400 invalid content, 403 nonlocal or browser origin/host mismatch, 404 unknown request, 409 conflicting final, 410 closed or expired, 503 storage unavailable. |

Use JSON with exactly the documented fields. A reply is nonblank and at most 1,600 UTF-16 units. The driver never supplies a destination. Repeated identical progress text produces a single notice per request. Different progress text can produce more notices. The first final locks the request, queues its answer and closes it in one transaction. Replayed finals cannot queue another answer, even after restart. Progress received after a final has no effect.

## Failure and recovery

The home worker scans every three seconds even when another node leads. It binds the reply port before attempting a registration. Each attempt is durably fenced before the POST, whose timeout is the smaller of eight seconds and the remaining deadline. A lost response, unexpected status or abandoned attempt cannot cause automatic re-registration. A committed progress or final is also evidence of acceptance. Otherwise the worker records `delivery_unknown` and queues the original channel notice in one transaction. A failed transaction leaves the attempt fenced; expiry reconciles it after 30 seconds or at the ten-minute deadline, whichever comes first. A request never attempted or accepted without a final times out at the deadline.

The channel, guild and authenticated reply bot ID come from the original request row. When changing a binding, keep the old bot slot and credential until outstanding replies finish. If that identity is unavailable, delivery is withheld rather than switching to the new reply bot or the ingress bot. Message outbox IDs determine ownership, not a reserved agent name. The shared stored-nonce sender suppresses mentions and embeds and never substitutes a different bot or destination. An interrupted Discord post is held rather than blindly redriven. An accepted outbox entry is not proof that Discord displayed it. A minute-based sweep prunes settled request and answer bodies after seven days; ID ownership and hashes remain. The outbox retains its normal retention policy.

External transport, subscriptions and service authorization belong to the separate driver.

## Verification level by service

The optional sidecar needs `ADK_MAILBOX_ENABLED=1` and the [base mailbox settings](../sidecars/remote-agent-mailbox/README.md#run-locally). Configure each additional service as a complete group. Omitting a group leaves that service off. Partial groups prevent startup.

- For `grokbot`, set `ADK_MAILBOX_GROK_URL`, `ADK_MAILBOX_GROK_KEY`, `ADK_MAILBOX_GROK_OWNER` and `ADK_MAILBOX_GROK_CLIENT_ID`. Require `client_id` in introspection for both MCP clients. Only Dot can subscribe to events.
- For `pickle`, set `ADK_MAILBOX_PICKLE_BIN` and `ADK_MAILBOX_PICKLE_HOME` to absolute paths. Use a pinned binary and a private directory. OhEasy keeps a plaintext `ledger.jsonl` there. Stop the sidecar before deleting the ledger.

Only Dot has completed a live exchange. Local protocol tests use fake receivers and do not certify the other services.

| Service label | Wake | Read and answer | Driver code | Evidence for the external side | Live exchange |
| --- | --- | --- | --- | --- | --- |
| `dot` (default) | Signed MCP Events webhook, at most two retries | MCP tools | Present, off by default | Test-channel event, read and final | First live round trip 2026-12-24, 16:15:44 to 16:18:42 KST (2 min 58 s) |
| `grokbot` | [Routine webhook](https://docs.grok.com/grok-bot/routine-triggers), one attempt | Same MCP tools through [GrokBot MCP](https://docs.grok.com/grok-bot/mcp) | Present, off by default | Documentation only. Whether a routine can call MCP tools without approval is not documented | Not verified |
| `pickle` | OhEasy `send`, one attempt | OhEasy `wait`, marked replies only | Present, off by default | Unofficial [OhEasy 0.7.1](https://github.com/fivetaku/oheasy/releases/tag/v0.7.1). Offline Linux `status` and `config` confirmed `OHEASY_HOME`. A fake CLI exercised `send` and `wait` | Not verified |
| `muse` | None | None | Absent, registration gets 403 | No approved path. Remote connector support is unconfirmed | Not verified |

Raise a level only after a real read and final in a test channel, and record the date and measured latency.

See the [optional local sidecar](../sidecars/remote-agent-mailbox/README.md) and its [operator approval checklist](design/remote-agent-sidecar-cautions.md#operator-decisions-before-live-use) before considering public exposure, IdP registration or an external account.
