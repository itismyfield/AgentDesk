# AgentDesk remote mailbox sidecar

An optional mailbox on the AgentDesk home node for one Dot account and, when separately configured, one GrokBot routine and one Pickle account. This is a separate Node.js process with its own dependencies; installing or starting AgentDesk does not enable it. The only inputs to this independent design are the [sidecar cautions](../../docs/design/remote-agent-sidecar-cautions.md) (including its protocol references) and the [AgentDesk mailbox contract](../../docs/remote-agent-mailbox.md). No third-party relay is used. The Pickle path runs the separately installed, unofficial OhEasy CLI; none of its code is included.

## Verification by service

| Service | Code | Default | Local evidence | Live exchange |
| --- | --- | --- | --- | --- |
| `dot` | MCP Events and mailbox tools | Off | Signed test callbacks and loopback replies | Unverified |
| `grokbot` | Routine and mailbox tools | Off | Fake routine and separate OAuth client grants | Unverified |
| `pickle` | OhEasy driver | Off | Fake CLI exchanges and an offline Linux 0.7.1 home-directory check | Unverified |
| `muse` | No driver | Off | Registration refused | Unverified |

## Run locally

Use the repository's Node.js LTS version from `.nvmrc`. In this directory run `npm ci --ignore-scripts`, `npm test` and `npm start`. Without `ADK_MAILBOX_ENABLED=1`, startup prints `mailbox disabled` and exits without creating a database, opening a socket or contacting another service. The tests use synthetic credentials and private temporary state; they never register an IdP, connect a Dot, or contact a production mailbox.

| Environment variable | Meaning when enabled |
| --- | --- |
| `ADK_MAILBOX_REGISTER`, `ADK_MAILBOX_REPLIES`, `ADK_MAILBOX_MCP` | Three distinct numeric loopback sockets; defaults: `127.0.0.1:43101`, `:43102`, `:43103`, respectively. Only AgentDesk listens on the reply socket. |
| `ADK_MAILBOX_STATE` | Absolute path to a dedicated durable directory owned by this account, mode 0700. One process exclusively owns its SQLite file. Do not use a shared or temporary directory. |
| `ADK_MAILBOX_KEY` | Secret supplied through the service environment by the operator's secret manager: exactly 32 random bytes encoded in base64. Keep it stable across restarts. A mismatched key prevents startup, not data loss. |
| `ADK_MAILBOX_RESOURCE` | Exact HTTPS audience ending in `/mcp`. The MCP listener **still binds only to loopback**. |
| `ADK_MAILBOX_ISSUER`, `ADK_MAILBOX_INTROSPECTION` | Trusted HTTPS issuer and its fixed RFC 7662 access-token introspection endpoint. Authorization-code flow, exact redirect URIs, state and PKCE S256 belong to the client and IdP; there is no local authorization server or dynamic registration. |
| `ADK_MAILBOX_CLIENT`, `ADK_MAILBOX_CLIENT_SECRET` | Pre-registered introspection client ID and secret. Only introspection receives them. Never configure a provider token here. |
| `ADK_MAILBOX_OWNER`, `ADK_MAILBOX_SERVICE`, `ADK_MAILBOX_CALLBACK_ORIGIN` | One exact IdP subject, one AgentDesk service label mapped exclusively to Dot (default `dot`), and one approved HTTPS callback origin. No default account or public callback is inferred. |
| `ADK_MAILBOX_GROK_URL`, `ADK_MAILBOX_GROK_KEY`, `ADK_MAILBOX_GROK_OWNER`, `ADK_MAILBOX_GROK_CLIENT_ID` | Enable service `grokbot`. Set all four or none: the HTTPS routine webhook URL, its bearer key, the exact IdP subject and the pre-registered OAuth client ID of the GrokBot MCP connection. |
| `ADK_MAILBOX_PICKLE_BIN`, `ADK_MAILBOX_PICKLE_HOME` | Enable service `pickle`. Set both or neither: absolute paths to a pinned OhEasy binary and to its dedicated state directory. Reviewed against OhEasy 0.7.1. |

Inject secret values from an OS secret manager; do not commit an environment file or export credentials into shared logs. The dedicated service account must have a working OS credential store. Subscription signing keys are stored there by opaque reference. SQLite holds encrypted request/answer bodies and callback URLs, not bearer tokens, client secrets or signing keys. The process logs neither requests nor payloads. If any key, directory, socket, subscription or grant is missing, no new work is accepted through the affected path.

## HTTP and delivery

Only authenticated `POST /mcp` is an MCP endpoint. `GET /.well-known/oauth-protected-resource/mcp` advertises the resource and issuer. The resource checks introspection, subject, audience, time and scope on every call. `mailbox:read` permits `read_request`; `mailbox:write` permits `reply` and `report_progress`; `mailbox:events` permits subscription management. Request IDs never choose a channel or destination. A valid grant for another subject cannot see whether an ID exists.

Subscribe to `mailbox.requested` with empty arguments. The sidecar verifies the signed challenge and stores a lease no longer than the requested TTL, 24 hours or the authorizing access token’s remaining lifetime, whichever is shortest. An omitted or null TTL uses the latter two bounds. Renew through the client. A single verified webhook receives only an opaque request ID, not user text. The adapter only sends to a resolved public address on the configured origin, retains the original TLS name and does not follow redirects or use ambient proxies. Cursors are null (no subscription history replay). Muse does not have an adapter.

### GrokBot

Off by default. A request sends one `POST` with a bearer key and only `{"request_id":"<uuid>"}` to the configured routine. The attempt is recorded first and is **never repeated**, because routines have no deduplication key. A timeout, 429, 5xx or restart with an unrecorded outcome reports progress once. A 2xx confirms receipt only. A 401 or 403 disables the key. SQLite retains only a keyed hash of the rejected key. Changing the URL alone leaves new registrations blocked with 403 until the key rotates.

GrokBot reads and answers through the same MCP tools with its own OAuth client. While it is configured, every introspection response must include `client_id`. This separates GrokBot from Dot even when both use the same IdP subject. A token without it gets 403. GrokBot cannot manage event subscriptions, and neither service can see the other's requests.

### Pickle

Off by default. OhEasy calls a private Pickle backend. Its disclaimer says that Pickle's terms forbid this and that the account can be restricted. Use it only for ordinary single messages. One human message causes at most one `send`; requests wait their turn, and one still waiting at its deadline times out.

- Point `ADK_MAILBOX_PICKLE_BIN` at the versioned binary, not the plugin's `bin/oheasy` launcher, which can download files. Set `OHEASY_HOME` to the dedicated `ADK_MAILBOX_PICKLE_HOME` directory for login and maintenance. Keep it private (0700). With separate temporary directories for `HOME` and `OHEASY_HOME`, the Linux 0.7.1 binary reported the latter in `status --to pickle` and wrote its configuration there.
- The child process receives only `HOME`, `PATH`, `OHEASY_HOME`, `OHEASY_NO_DOWNLOAD` and `OHEASY_WAIT_CAP`. No shell is used. OhEasy accepts the question only as a command argument, so other local users may see it in the process list while `send` runs.
- Each question carries a `[ADK-<first eight ID characters>]` marker. Only completed replies that repeat it are used. After an unmarked reply, waiting continues until a marked answer arrives or the request expires. After a restart, OhEasy only returns replies that follow the last message in the Pickle room, so do not write there from the phone while a request is pending.
- The sidecar saves all numbered parts of a long answer together in the encrypted reply queue. Each part fits 1,600 UTF-16 units. A 204 releases the next part, including the last one (`final`). After restart, pending parts resume from that queue. A permanent rejection stops the sequence. When Pickle asks for input, the channel gets one notice. The sidecar never answers approval cards.
- OhEasy keeps questions and answers **in plain text** in `ledger.jsonl` under `ADK_MAILBOX_PICKLE_HOME`. The sidecar does not purge them. To delete them, stop the sidecar and remove that file. To end the session as well, run `oheasy logout --to pickle` with the same environment first, then remove the directory.

## Delivery and recovery

The private listener commits the original request and its pending wake together before acknowledging it. Duplicate matching registration has no second effect. A Dot wake timeout or 5xx has at most two retries (one and four seconds), always with the original event ID and body. Expiry, finalization and unsubscribe fence further sends. An uncertain or unsuccessful wake reports progress once; it can never finalize an answer. A definitive Dot receiver authorization/closure response disables that subscription. AgentDesk alone owns its original deadline; ten minutes from local receipt is only an outer bound.

A final's contents are locked before POST to AgentDesk. Retries after transport loss or 503 always send the same body, after one second, then every four seconds until the ten-minute local deadline, even across restart. A 204 acknowledges a **mailbox commit**, not Discord display. Hard errors, a still-pending write and an exhausted unknown outcome are distinct tool results. Conflicting finals get a 409 result, and no progress is sent after final. Pending bodies are purged on closure or expiry; minimal deduplication records are kept for seven further days.

Before any live trial, complete the [operator approval checklist](../../docs/design/remote-agent-sidecar-cautions.md#operator-decisions-before-live-use). No tunnel, public endpoint, external identity, Discord binding or linked service is set up by this package.
