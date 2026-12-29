# AgentDesk remote mailbox sidecar

The optional mailbox on the AgentDesk home node supports one Dot account and an optional Gemini custom app. It runs as a separate Node.js process with its own dependencies. Installing or starting AgentDesk does not enable it. The only inputs to this independent design are the [sidecar cautions](../../docs/design/remote-agent-sidecar-cautions.md) (including its protocol references) and the [AgentDesk mailbox contract](../../docs/remote-agent-mailbox.md). No third-party relay is used.

## Verification by service

| Service | Code | Default | Local evidence | Live exchange |
| --- | --- | --- | --- | --- |
| `dot` | MCP Events and mailbox tools | Off | Signed test callbacks and loopback replies | First live round trip 2026-12-24, 16:15:44 to 16:18:42 KST (2 min 58 s) |
| `muse` | No driver | Off | Registration refused | Unverified |

## Run locally

Use the repository's Node.js LTS version from `.nvmrc`. In this directory run `npm ci --ignore-scripts`, `npm test` and `npm start`. Without `ADK_MAILBOX_ENABLED=1`, startup prints `mailbox disabled` and exits without creating a database, opening a socket or contacting another service. The tests use synthetic credentials and private temporary state; they never register an IdP, connect a Dot, or contact a production mailbox.

| Environment variable | Meaning when enabled |
| --- | --- |
| `ADK_MAILBOX_REGISTER`, `ADK_MAILBOX_REPLIES`, `ADK_MAILBOX_MCP` | Three distinct numeric loopback sockets; defaults: `127.0.0.1:43101`, `:43102`, `:43103`, respectively. Only AgentDesk listens on the reply socket. |
| `ADK_MAILBOX_STATE` | Absolute path to a dedicated durable directory owned by this account, mode 0700. One process exclusively owns its SQLite file. Do not use a shared or temporary directory. |
| `ADK_MAILBOX_PUBLISH_TOKEN` | Optional independent secret for Dot. Use at least 32 random printable ASCII characters without whitespace. Match the server's private `credential/mailbox_publish_token` file. Omit to disable publication. |
| `ADK_MAILBOX_KEY` | Secret supplied through the service environment by the operator's secret manager: exactly 32 random bytes encoded in base64. Keep it stable across restarts. A mismatched key prevents startup, not data loss. |
| `ADK_MAILBOX_RESOURCE` | Exact HTTPS audience ending in `/mcp`. The MCP listener **still binds only to loopback**. |
| `ADK_MAILBOX_ISSUER`, `ADK_MAILBOX_INTROSPECTION` | Trusted HTTPS issuer and its fixed RFC 7662 access-token introspection endpoint. Authorization-code flow, exact redirect URIs, state and PKCE S256 belong to the client and IdP; there is no local authorization server or dynamic registration. |
| `ADK_MAILBOX_CLIENT`, `ADK_MAILBOX_CLIENT_SECRET` | Pre-registered introspection client ID and secret. Only introspection receives them. Never configure a provider token here. |
| `ADK_MAILBOX_DOT_CLIENT` | Dot’s OAuth client ID. Set this to the app’s registered ID, distinct from the Gemini app. The introspection credentials identify the verifier and are never a fallback. |
| `ADK_MAILBOX_OWNER`, `ADK_MAILBOX_SERVICE`, `ADK_MAILBOX_CALLBACK_ORIGIN` | One exact IdP subject, one AgentDesk service label mapped exclusively to Dot (default `dot`; `grok`, `grokbot`, `pickle` and `muse` prevent startup), and one approved HTTPS callback origin. No default account or public callback is inferred. |

Inject secret values from an OS secret manager; do not commit an environment file or export credentials into shared logs. The dedicated service account must have a working OS credential store. Subscription signing keys are stored there by opaque reference. SQLite holds encrypted request/answer bodies and callback URLs, not bearer tokens, client secrets or signing keys. The process logs neither requests nor payloads. If any key, directory, socket, subscription or grant is missing, no new work is accepted through the affected path.

## HTTP and delivery

Only authenticated `POST /mcp` is an MCP endpoint. `GET /.well-known/oauth-protected-resource/mcp` advertises the resource, issuer and supported scopes. The resource checks the token, subject, audience, time and scope on every call. Dot uses the existing introspection endpoint and credentials. `mailbox:read` permits `read_request`. `mailbox:write` permits `reply`, `report_progress` and, when enabled, `publish_message`. `mailbox:events` permits subscription management. Request IDs never choose a channel or destination. A valid grant for another subject cannot see whether an ID exists.

With `ADK_MAILBOX_DOT_CLIENT` set, Dot requires both the configured subject and an exact `client_id` from introspection. An absent or different ID is refused. Omitting this setting keeps subject-based access and prints a startup warning. The work client is always excluded from Dot access when work is enabled. Before starting the sidecar, revoke this subject's grants for the resource held by any client other than Dot, including a former GrokBot client, and block that client from obtaining new ones.

Subscribe to `mailbox.requested` with empty arguments. The sidecar verifies the signed challenge and stores a lease no longer than the requested TTL, 24 hours or the authorizing access token’s remaining lifetime, whichever is shortest. An omitted or null TTL uses the latter two bounds. Renew through the client. A single verified webhook receives only an opaque request ID, not user text. The adapter only sends to a resolved public address on the configured origin, retains the original TLS name and does not follow redirects or use ambient proxies. Cursors are null (no subscription history replay). Muse does not have an adapter.

Each process allows eight general verifications, two work verifications and two extra checks for the most recently verified Dot access token. Only its SHA-256 digest and expiry determine eligibility for the extra capacity. A matching request can also use general capacity. First use and token changes need a general slot. The mailbox still checks every grant with the issuer on each Dot request, including opaque tokens. Excess calls and verifier outages return 503. At most 256 refusal statuses are kept by token digest for five seconds. No token text, grant or outage is cached.

## Gemini

Leave `ADK_MAILBOX_WORK_SUBJECT` unset to disable external work. A live Gemini connection has not been verified. Check [Gemini custom app availability and setup](https://support.google.com/gemini/answer/17209137) before registering a client.

Register a separate subject and a dedicated OAuth client with your identity provider. Start with a public client (no client secret) using the [authorization code flow](https://developers.google.com/connected-apps/mcp/oauth) with PKCE S256. For this mailbox, allow only the redirect URI pattern `https://oauth-redirect.googleusercontent.com/r/user_bound_custom-mcp-*`. If the provider cannot enforce that restriction, stop setup. Do not allow other Google redirect URIs.

Allow only `work:submit` and `work:read` for this subject and client. Request both scopes and the exact `ADK_MAILBOX_RESOURCE` URI. Set the access token lifetime to **10 minutes** for this app alone (`accessTokenDurationMinutes` in Pocket ID). Keep Dot's lifetime and introspection credentials unchanged.

Only a token whose `client_id` matches `ADK_MAILBOX_WORK_CLIENT` selects local signature verification. The sidecar obtains the HTTPS `jwks_uri` from the configured issuer’s `/.well-known/openid-configuration` and accepts only RS256 `at+jwt` access tokens. It checks the signed issuer, audience, issue time, optional not-before time, expiry, subject, client ID and scopes. Key lookups are shared for 30 seconds, including failures. A newly rotated key may take that long to become usable.

Revoking the app at the issuer can leave an issued token usable until expiry. To block the next work request, remove the principal from the home allowlist and apply the change. To disable all external work, remove the three work settings and restart the sidecar.

Configure `ADK_MAILBOX_WORK_SUBJECT`, `ADK_MAILBOX_WORK_CLIENT` and `ADK_MAILBOX_WORK_TOKEN`. The last value must match the private work token on the home node. Use at least 32 random printable ASCII characters without whitespace and keep it distinct from the Dot publish token. Register the lower-case hex SHA-256 of UTF-8 `JSON.stringify([issuer, resource, subject, clientId])` in [the application allowlist](../../docs/remote-agent-mailbox.md#external-work). Use the exact same strings on both sides.

In the Gemini web app, open **Settings → Connected Apps → Custom apps** and add a custom app. Enter the public HTTPS MCP server URL ending in `/mcp`. Expand **Advanced features** and enter the work client ID from `ADK_MAILBOX_WORK_CLIENT`. Leave the client secret blank for the public client and follow the authorization prompts.

Gemini can choose an agent from the `agent` field of `submit_work`. The enum lists the IDs available to this account. The description pairs each ID with its display name when available. Send the ID. If the private probe fails or returns an empty or invalid list, the work tools stay hidden. Older servers omit the list, so the field still accepts a typed ID during an upgrade.

Generate a random UUID for each new task. Keep the original UUID for retries and check `work_status` on a conflict. Keep using that ID while the task is waiting or running. Once the task has ended and its original ten-minute approval window has elapsed, even identical submissions conflict. Use a fresh UUID for new work. The original UUID still works for `work_status` and `work_result` during retention.

This grant has no Dot tools or event subscription. Gemini asks for confirmation before every write (`submit_work`). Both `work_status` and `work_result` are read-only. To verify the connection, submit a harmless request. The owner must still review the Decision forum card and press **Start** before the agent runs.

Apply per-source rate limits at the public proxy. The sidecar does not block authenticated clients based on a shared count of HTTP errors. Invalid work input, a conflicting request ID and a busy or rate-limited mailbox each have a distinct fixed error. Other failures hide private details.

## Independent publication

Dot can use its existing write grant once the server confirms the shared credential and a configured [Dot binding](../../docs/remote-agent-mailbox.md#optional-publication-by-dot). Pass only `publication_id` (a UUID) and `text`. Reuse that UUID for retries. A 202 records a pending encrypted intent. A 204 acknowledges the AgentDesk commit. Neither confirms Discord display. Each part counts toward the rolling limit of 60 Discord messages per hour. An immediate 429 refuses the whole publication. If AgentDesk returns 429 after a 202, the sidecar keeps the encrypted text and retries the same ID after an hour. No subscription or open question is needed.

The sidecar queries the fixed loopback `/capabilities` endpoint. A legacy or unavailable server leaves replies at 1,600 UTF-16 units with no publication tool. A compatible server allows 8,000 units, even without publication. New long writes, their ordered successors and publications use separate SQLite storage. An old sidecar cannot dispatch them as short replies. Restore both upgraded components to resume pending work. Request deadlines still apply. A pending publication can survive downtime without a request deadline.

## Delivery and recovery

The private listener commits the original request and its pending wake together before acknowledging it. Duplicate matching registration has no second effect. A Dot wake timeout or 5xx has at most two retries (one and four seconds), always with the original event ID and body. Expiry, finalization and unsubscribe fence further sends. An uncertain or unsuccessful wake reports progress once; it can never finalize an answer. A definitive Dot receiver authorization/closure response disables that subscription. AgentDesk alone owns its original deadline; ten minutes from local receipt is only an outer bound.

A final's contents are locked before POST to AgentDesk. Retries after transport loss or 503 always send the same body, after one second, then every four seconds until the ten-minute local deadline, even across restart. A 204 acknowledges a **mailbox commit**, not Discord display. Hard errors, a still-pending write and an exhausted unknown outcome are distinct tool results. Conflicting finals get a 409 result, and queued progress is delivered before the final. Final acceptance cancels pending wakes and closes admission of new progress. Pending bodies are purged on closure or expiry; minimal deduplication records are kept for seven further days.

Before any live trial, complete the [operator approval checklist](../../docs/design/remote-agent-sidecar-cautions.md#operator-decisions-before-live-use). No tunnel, public endpoint, external identity, Discord binding or linked service is set up by this package.
