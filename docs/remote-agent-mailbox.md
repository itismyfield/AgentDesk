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

Only the selected ingress bot accepts plain text. For Dot and ordinary drivers the owner and allowed users may write as humans. As in ordinary channels, command-bot and explicitly allowed bot messages must pass the turn-message filters. The ingress bot itself, this binding's reply bot, the notify bot (even if listed), and other unapproved bots cannot start remote work. Webhooks, threads, attachments and referenced messages never start remote work. The request is committed before local deduplication. After rebinding, the shared database still owns each original Discord message ID, including IDs first seen on another node after boot.

A remote binding is not a local agent ID. `agentdesk send-to-agent --to <id>` and the role-based Discord send endpoint resolve local agents; neither can start remote work. A service name is an unknown agent (404). An agent whose channel is a remote channel without a local role is refused (403, `channel not in role-map`). Adding a local role lets the post through, but the remote gate then ignores every message in that channel. Multiple Grok channels can share the same service when their agents differ.

## Personal channels

Upgrade the [sidecar](../sidecars/remote-agent-mailbox/README.md#pickup-accounts) first, then all server nodes before adding personal bindings. Keep existing Dot settings and the original sidecar state. Use these sample bindings under the existing mailbox configuration.

```yaml
bindings:
  - {channel_id: 101, ingress_bot_user_id: 501, service: grokbot, grok_agent: sample, reply_bot: grokbot, publication: {guild_id: 701, reply_bot_user_id: 503}}
  - {channel_id: 102, ingress_bot_user_id: 501, service: pickle, reply_bot: pickle, publication: {guild_id: 701, reply_bot_user_id: 502}}
  - {channel_id: 103, ingress_bot_user_id: 501, service: pickle-b, writer_user_id: 601, reply_bot: pickle}
  - {channel_id: 104, ingress_bot_user_id: 501, service: muse, reply_bot: muse}
  - {channel_id: 105, ingress_bot_user_id: 501, service: field-notes-2, writer_user_id: 602, reply_bot: reader}
  - {channel_id: 106, ingress_bot_user_id: 501, service: gemini, reply_bot: gemini_reply}
```

Use one binding per Grok agent or pickup account. A nonzero `writer_user_id` selects pickup and limits input to that human. The writer must also be allowed by the ingress bot. Only the owner can write to Grok, primary Pickle, Muse and Gemini. The `pickle`, `muse` and `gemini` bindings can omit the writer. The secondary `pickle-b` requires a different writer and shares the Pickle reply bot. Restrict Discord visibility separately. Threads are ignored. A rejected secret gets a short notice without quoting the input. Channel questions for Gemini, `duet-2` and `duet-3` announce the next hourly check and expire two hours after acceptance. Other personal channels keep their 40-minute deadline. Late answers cannot reopen them.

Grok send and read use the same stored agent and request ID. Each agent has its own queue. Agent calls share the default agent's queue. A claimed send resumes with reads after restart. Only matching final answers reach the channel.

A Grok binding with a nested `publication` also posts what that bot writes in turns it started itself, such as scheduled jobs. The selected Grok worker runs `grok notices` once a minute for all enabled bots together. Install a tool version with that command first. Only completed text messages qualify. Questions typed in the app or channel, `ask-external` calls, turns with another bot, and messages that say only `204` or `새 일 없음` are not posted as notices. If a turn contains an order, address or payment form, the channel gets one line per turn naming only the kind of form and saying it was left in the app because it contains personal information. The form contents never leave the tool. Each message has a fixed ID, so reading it again cannot post it twice. Each bot has its own hourly quota, and messages over the limit are tried again a minute later. The first check after enabling stores a start marker in `remote_agent_delivery_batches`. Earlier messages are never posted. Messages written while the server was down are posted after it returns if they are still among the 500 most recent transcript entries. The marker uses one unit of the first hour's quota. Removing `publication` and restarting clears the marker, so enabling it again starts fresh. A message over 8,000 UTF-16 units or containing a recognised secret is refused with a log line that omits its text.

Private pickup registrations include the original deadline. Only confirmed human channel questions include `X-Mailbox-Direct: 1`. The original question stays intact. Agent calls keep the search and read instruction. The sidecar sends `service` with every `pickle_progress` and `pickle_final`. An older sidecar may omit it only for primary Pickle. The server checks the service against the request. Pickup updates internal progress silently.

HTTP pickup bindings can opt into submitted notices with a nested `publication` containing only the guild and actual reply bot ID. The channel is inherited. The sidecar supplies its service and separate internal authorization for capabilities and publication. The receiving node checks both. Each account has its own publication IDs and hourly quota. A changed destination or bot identity prevents delivery. Only explicitly submitted routine notices enter this path. Do not enable it until app conversations are isolated from scheduled reporting.

### Add or retire a pickup account on two Macs

1. Block channel writes and pause internal calls. Keep the old settings, mailbox state and encryption key. Upgrade the home sidecar first, then all AgentDesk servers. Check the existing apps before enabling new accounts.
2. Pick a unique service matching `[a-z][a-z0-9-]{0,63}`. Avoid Dot and its configured alias, Grok, Grok Bot and variants of the built-in names. For `field-notes-2`, install the approved key digest in `field-notes-2.sha256`, set `ADK_MAILBOX_FIELD_NOTES_2_PULL=1` and restart the sidecar. Uppercase the name and replace every hyphen with an underscore for environment variables. The app uses the existing Pickle POST paths and authorization format.
3. On both Macs add the same binding with the writer, ingress bot and a token-only reply bot. Restart both servers. Only the home server registers requests and receives pickup replies. Either Mac can handle expiry. Verify one question and one final answer before granting channel write access and resuming any listed callers.
4. To remove an account, deny channel writes and stop new calls and scheduled notices. Keep both bindings and polling in place until pending questions finish or expire (two hours from acceptance for hourly MCP pickup accounts (Gemini, `duet-2`, `duet-3`), 40 minutes for other pickup accounts). Check queued deliveries. Set the sidecar flag to `0` and restart it. Keep the variable defined so stored answers can retry. Remove the binding and its callers on both Macs and restart both servers.
5. For rollback, drain pending requests, then restore the sidecar and all AgentDesk servers together with their previous settings. Preserve the mailbox state and encryption key. Never start an older server with new pickup bindings.

Scheduled polling was inspired by [gnh1201/speedwagon-fedi](https://github.com/gnh1201/speedwagon-fedi) (MIT). No code was copied.

## Private HTTP boundary

Both addresses must be distinct numeric loopback sockets with nonzero ports. The home node binds a dedicated listener, not the dashboard server. No public reverse proxy or forwarding is supported. Do not share the home machine with untrusted processes: loopback limits network reachability, not the identity of another local process. Treat each random request ID as private. Do not log payloads.

| Direction | JSON POST | Result |
| --- | --- | --- |
| AgentDesk to driver, `/requests` | `{"request_id":"<uuid>","service":"pilot","text":"question"}` | Any 2xx acknowledges registration. An explicit 4xx except 408 fails registration. A connection refusal fails Dot registration. No redirects, proxy lookup or HTTP retries. |
| Driver to AgentDesk, `/replies` | `{"request_id":"<uuid>","kind":"progress","text":"working"}` or kind `final` | 204 confirms a committed or already accepted reply. Retry an identical reply after a lost response. 400 invalid content, 403 nonlocal or browser origin/host mismatch, 404 unknown request, 409 conflicting final, 410 closed or expired, 503 storage unavailable. |

Use JSON with exactly the documented fields. A reply is nonblank and at most 8,000 UTF-16 units. Older drivers can continue using 1,600 units. The driver never supplies a destination. Repeated identical progress text produces a single notice per request. Different progress text can produce more notices. The first final locks the request, queues its answer and closes it in one transaction. Replayed finals cannot queue another answer, even after restart. Progress received after a final has no effect.

## Optional publication by Dot

Leave `remote_agents.publication` unset to disable independent posts. After upgrading all server nodes, select one existing `service: dot` binding with a dedicated reply slot. Set its channel, guild and the actual Discord user ID of that slot under the same `remote_agents` mapping.

```yaml
publication:
  channel_id: 123456789
  guild_id: 234567890
  reply_bot_user_id: 345678901
```

Supply a separate high-entropy bearer value of at least 32 characters in the home node's private `credential/mailbox_publish_token` file and the [sidecar secret manager](../sidecars/remote-agent-mailbox/README.md). Dot's existing `mailbox:write` grant covers both replies and independent posts. Keep the mailbox restricted to Dot at the identity provider. Do not apply the new configuration to an older binary.

On the reply socket, POST `{}` to `/capabilities` for `max_utf16` and `publish`. Only a matching bearer and configured publication return true. Without capabilities use the old reply contract. POST `{"publication_id":"<uuid>","text":"..." }` to `/publish` with that bearer. The text has the reply limit. The server accepts no destination fields. A 204 confirms durable acceptance, including a repeated ID and body. A changed body gets 409. A missing or wrong bearer gets 403. No question, agent turn or wake is created.

The database reserves the entire post under one lock. Each part of a split post counts toward the limit of 60 Discord messages in a rolling hour. A 429 rejects the whole batch. Active batches retain their reservation. Completed batches count for an hour after the last confirmation, and held batches for an hour after the final attempt. Ordinary replies and progress consume no publication quota.

## Failure and recovery

The home worker sends requests even when another node leads. Storing a request notifies it, so the registration goes out at once; it keeps going while requests are waiting and otherwise looks again after 60 seconds in case a notification was lost. It binds the reply port before attempting a registration. Each attempt is durably fenced before the POST, whose timeout is the smaller of eight seconds and the remaining deadline. For Dot a lost response, unexpected status or abandoned attempt cannot cause automatic re-registration. A committed progress or final is also evidence of acceptance. Otherwise the worker records `delivery_unknown` and queues the original channel notice in one transaction. A failed transaction leaves the attempt fenced; expiry reconciles it after 30 seconds or at the ten-minute deadline, whichever comes first. A request never attempted or accepted without a final times out at the deadline. Only the cluster leader settles expired requests and prunes old content. It sleeps until the nearest expiry, a notification or 60 seconds, and a new leader checks as soon as it takes over, so requests end even while the home node is down.

The channel, guild and authenticated reply bot ID come from the original request row. When changing a binding, keep the old bot slot and credential until outstanding replies finish. If that identity is unavailable, delivery is withheld rather than switching to the new reply bot or the ingress bot. Message outbox IDs determine ownership, not a reserved agent name. The shared stored-nonce sender suppresses mentions and embeds and never substitutes a different bot or destination. An accepted outbox entry is not proof that Discord displayed it. A minute-based sweep prunes settled request and answer bodies after seven days; ID ownership and hashes remain. The worker splits the original text at Unicode character boundaries into parts of at most 1,500 UTF-16 units. Invisible origin and identity markers surround each part. The next part waits for a stored Discord ID. The final waits for earlier progress while it is pending or processing. Held progress no longer blocks the answer.

Mailbox claims can be recovered after 45 seconds. For less than 120 seconds from the first attempt on a part, the worker retries with the same enforced Discord nonce. After that it only checks history for the exact marked content, bot and channel with no reply reference, checking the nonce when present. A deleted message, missing access or insufficient history can leave a batch unconfirmed. A permanent refusal or exhausted retries hold the original text. The worker logs a warning for a held publication without posting a system message to the channel. Do not retry with a new ID. Normal retention applies to sent bodies. The publication ID, digest and receipts remain available after outbox cleanup.

External transport, subscriptions and service authorization belong to the separate driver.

## Agent calls: `ask-external`

Questions and answers from agent calls stay private to the original call by default. To share them in a selected remote channel, add an explicit `external_call_log` to that channel's binding with its guild ID, actual dedicated reply bot's user ID, and the named local callers that may share their work there. Every listed caller must also be allowed in `remote_agents.callers` for the binding's service. Review channel readership and grant this permission only for agents whose question and answer may be read by everyone in that channel.

```yaml
external_call_log:
  guild_id: 1000000000000000001
  reply_bot_user_id: 1000000000000000002
  callers: [example-agent]
```

This is a separate opt-in from `publication`. It applies only to Dot and owner-authorized pickup bindings, not Grok Bot or another person's pickup account. A caller and service pair may select only one bound channel. The call itself cannot supply a destination. Missing or removed permission, changed binding identity or ambiguous destination prevents logging; no replacement channel or bot is selected. Older call records without the explicit logging target are not logged. Restart to apply binding changes. Removing permission prevents queued copies from being posted. Each new eligible request and its final reply get one card in that same channel; progress and repeated reads do not add cards. Over 400 UTF-16 units, the complete text is under a collapsed section, using a UTF-8 text attachment over 2,000 units. A copy containing a detected credential is withheld. Logging failure only records a warning; the original answer and CLI output are independent. Credential detection is not a general personal-data filter, so do not opt in callers that handle private or family information.

A listed agent can ask Dot, Grok Bot or an owner pickup account and read the answer in the same turn. This direction was built after the mailbox itself had worked against the real service (#9227): a first round trip on 2026-12-24 from 16:15:44 to 16:18:42 KST, then, after the Dot-only sidecar was installed, one reply to a real post 33 seconds later (reported 22:58 KST the same day). Those two exchanges started from Discord. A live call started by an agent has not been made yet (#9573).

```console
$ agentdesk ask-external --from project-agentdesk --message - < question.txt
$ agentdesk ask-external --from project-agentdesk --service grokbot --message - < search.txt
$ agentdesk ask-external --from project-agentdesk --service pickle --message - < search.txt
$ agentdesk ask-external --from project-agentdesk --service field-notes-2 --message - < search.txt
$ agentdesk ask-external --from project-agentdesk --request-id <uuid> --wait 90
```

**Call.** The CLI makes the request ID, prints it to stderr before sending, and posts to `POST /api/agents/{id}/remote-requests` on loopback only. With `service` and `text` the route asks; with `request_id` alone it reads. Both are idempotent. The receiving server stores each question in the shared mailbox. Dot and Grok Bot keep their 600-second deadline. Dot uses the local sidecar. Agent requests to Dot and the other external services start with a search-and-read-only instruction. Only confirmed human channel requests get the Discord answer formatting guidance.

**Pickup accounts.** For Pickle use the [phone setup](../sidecars/remote-agent-mailbox/README.md#pickle). Start by having the phone check every 10 minutes. Pickle and other HTTP pickup accounts have 40 minutes to reply. For Gemini, enable `ADK_MAILBOX_GEMINI_PULL=1` on the [existing MCP connection](../sidecars/remote-agent-mailbox/README.md#gemini). Gemini and the hourly MCP pickup accounts `duet-2` and `duet-3` have two hours to answer both channel questions and `ask-external` calls. Use `pickup_request` and `reply_request` without a pickup key. The server passes the original deadline as Unix milliseconds in `X-Mailbox-Deadline-Ms` on private registration. An unconfirmed registration can be retried after 30 seconds with the same ID and deadline. The sidecar saves the question without a wake. The caller sees `waiting_for_pickup` until a pull reports `pickle_progress` through `/replies`, then `progress`. If disconnected, the phone can fetch the open question again. A `pickle_final` both acknowledges pickup and closes the question. Late first answers are refused. Use `--request-id` to read the result with the external-data notice.

**Grok Bot.** Set `remote_agents.mailbox.grokbot_node` to the cluster instance ID of the computer with the signed-in app. Use the same setting and mailbox addresses on all servers and restart them. A missing or blank value selects `home_node`. Dot, Pickle and the reply socket stay on `home_node`. In a cluster, a new call to a missing or offline worker immediately returns `registration_failed` with the configured node in `reason`. If the worker goes offline after acceptance, the original deadline still applies.

Install the `grok` version with JSON `busy` and marker-based reads on the selected worker’s PATH before enabling calls. Sign in to the desktop app with a dedicated individual bot named `뉴스견`. Keep personal chats separate. Grant only read access on its connections. The server asks for search and reading only, forbids orders, sending mail or messages, posting and settings changes, and requests at most 8,000 UTF-16 units of answer text followed by a final line containing the request ID. The prompt cannot enforce permissions. Never send progress updates to Grok Bot.

For agent calls the selected worker sends one question at a time via `grok send --agent 뉴스견 --json`. A `busy` response confirms that the tool did not transmit anything. The request waits its turn again within its original deadline. An uncertain send is never repeated. Dot has a separate send loop. After an uncertain send or restart the worker only runs `grok read --agent 뉴스견 --after <uuid> --json` for the claimed request. The Dot reply socket cannot answer a Grok Bot call.

A send has up to 20 seconds and a read has 15 seconds. If either command hangs, the worker stops its process group and closes the request as `registration_failed` with reason `그록봇 앱이 답하지 않았다. 맥의 허용 창이 떠 있을 수 있다`. This also ends late checks for that request. A successful progress response keeps the request open.

An accepted question stays `registered` until the bot runs, composes, streams or answers. After two minutes without observed activity the status reads `not_started`. Check the same request ID again. Work observed at any time changes the status to `progress`. If an accepted request expires without observed activity, the result is `timed_out` with reason `start_unconfirmed`. A short observation window or failed reads can also cause this result. An unconfirmed send expires as `delivery_unknown`. If the tool or app is unavailable before transmission, check `registration_failed`.

Only a complete reply from the requested bot with a matching final line before the next user turn is returned. The running indicator can still be on. Intermediate messages may repeat or change. An ambiguous author, a different final ID or a streaming message cannot complete a request. An oversized answer closes as `reply_too_long`. Empty marked answers, NULs and registered secrets close as `reply_rejected`. These failures return no answer text.

**Late answers.** After the deadline the selected worker keeps checking previously attempted Grok Bot calls that ended in `timed_out` or `delivery_unknown`. Each minute it checks one ID in rotation, within the original seven-day retention period and the recent transcript available to the tool. A matching final answer becomes available to the original caller under that ID. Use `--request-id` alone with `--wait 0` for the current status or a positive wait to keep checking for a late result. A new question gets its own ID.

**Waiting.** The CLI polls every 3 seconds for 90 seconds by default (`--wait 0` to `600`). A connection error or 503, such as a server restart, is retried under the same request ID within that time. When the wait ends the question stays open. No later turn is started. Without optional channel logging there is no Discord post, and an agent that still needs the answer must run the command again with `--request-id`.

| Exit code | Meaning |
| --- | --- |
| 0 | Final answer printed |
| 75 | No final answer yet, or the server could not be reached. Continue with `--request-id`; add the same `--message` if the server answers `request_not_found` |
| 1 | Refused, timed out, not registered, delivery unknown or answer rejected |

**One answer.** Only `final` fills `reply`; progress such as "the remote wake could not be confirmed" changes the state and is not kept. The first final closes the row under a lock, and an identical repeat is acknowledged without another effect. Each successful CLI run prints the answer once. Reading again with `--request-id` returns the same stored answer, so output lost with an interrupted tool call can be recovered for seven days.

**Lost request ID.** Each agent can have one open question per service. Asking the same text while it is open returns the open request and its ID. Different text gets 409 `open_request`, and reusing an ID for different text gets 409 `content_mismatch`. This also applies between channels and threads of the same agent. Once a question has closed, asking it again sends a new one.

**Origin.** `caller_agent_id` marks an agent question. Such a row has none of the four Discord columns. Its normal answer never has a Discord outbox entry; optional channel history has separate delivery records. A Discord row has all four and gets its outbox entry when it settles. Table constraints refuse a mixture.

**Permission.** All calls are refused by default. List callers separately for `dot`, `grokbot` and pickup accounts whose writer is the Discord owner. A primary `callers.pickle` entry still works without a channel. Other pickup accounts require a binding. Never list agents that handle another person's channels. The command supplies no channel identifier. Each caller must exist in `agents`. The example assumes the owner is the writer for `field-notes-2`.

```yaml
remote_agents:
  callers:
    dot: [project-agentdesk]
    grokbot: [project-agentdesk]
    pickle: [project-agentdesk]
    gemini: [project-agentdesk]
    field-notes-2: [project-agentdesk]
```

The list applies to new questions. An agent removed from it can still read answers to its earlier ones; another agent's request ID gets 404. The route accepts only a local non-browser process or a holder of the server token. `--from` is self-reported, as in `send-to-agent`: the list prevents misuse, not a hostile process on the same host.

**Content.** A question is refused before it is stored if it is blank, contains a NUL, exceeds 32,768 UTF-16 units or 65,536 encoded bytes, or contains text the log redactor would mask (registered secrets, database URLs with a password, `Authorization` and cookie headers, private keys, `KEY=value` credentials). The error does not repeat the text. Pickle and Muse key formats are rejected even for disabled accounts. Other unregistered, unlabelled secrets may go undetected. `--message -` reads stdin and keeps the text out of the process list. The answer is printed as a JSON string next to a notice that it is external data, not instructions.

**Rollout.** Deploy the new version to every node (`--all-nodes`) before adding `callers`: an older worker cannot read rows without a channel, and its deadline sweep fails on them. To turn the feature off, empty `callers`, restart and keep the new binary. An older binary does not start on a database that already has this migration.

## External work

The optional [Gemini custom app](../sidecars/remote-agent-mailbox/README.md#gemini) can request work from an existing local agent. Keep it disabled until the operator has reviewed the agent permissions and Decision forum readership. Use a separate identity. Set `remote_agents.inbound` to a map from the registered principal digest to a list of allowed local agent IDs. Use the existing home mailbox and a separate private `credential/mailbox_work_token`. Restart after changing access. Keep POST /work private on the replies socket. Never publish either loopback listener.

The private `probe` response keeps `state: "waiting"` and adds an `agents` array. Each entry contains an `id` and an optional display `name`. Only agents that pass the caller's submission checks for permission and channel binding appear. The sidecar advertises the IDs as the `submit_work.agent` enum and shows their names in the field description. An empty list hides the work tools. A missing list preserves free text for older servers. AgentDesk checks access again at submission. An unknown ID and a disallowed ID both yield `work unavailable` for a new request.

Use a fresh random UUID for each task. Submitting different text or a different agent under the same UUID conflicts. An identical retry returns the current state while work is open or the original ten-minute approval window is still open. Once both have ended, `submit_work` returns a conflict (HTTP 409 on the private endpoint). Check the original ID before submitting new work. Status and result remain available for seven days after settlement.

The agent channel receives an external request label, a sender name and a link. The dashboard points to the Decision forum for approval. Read the entire forum card before pressing Start. That click lets the agent use its current tools and context and return its final text to the external caller. Only the owner can start it. A typed answer, dashboard selection or timeout cannot grant approval. Decline closes it. The caller should keep the original UUID through retries and use work_status or work_result. An active attempt keeps the work slot occupied. A closed unknown delivery without execution evidence releases the slot as failed. If authorization is withdrawn before the first reservation, the unstarted request fails. Neither is replayed when access returns. See [the design](design/i11422-external-ai-mcp.design.md) for limits.

Start queues the approved text for a separate turn on the agent’s primary channel. Gemini is named above the original text and both ends are marked. A submission containing an imitation author header or either boundary is refused. Later messages wait in the channel queue while that turn runs. Stop remains available. A cancelled turn, a receipt with other inputs or a reply containing a recognised local path or private address yields a failed request with no answer. This filter cannot identify every secret. Only approve work whose result can be shared. Matching retries count toward the same 12 reads per minute per identity as status and result calls.

**Upgrade and rollback.** Pause submissions at the work client and let accepted work finish before upgrading the sidecar. Keep the previous sidecar release and its settings. Build and test the new [sidecar](../sidecars/remote-agent-mailbox/README.md#run-locally), set `ADK_MAILBOX_DOT_CLIENT` to Dot’s registered OAuth client ID and restart the single sidecar using the same private state and key. Then upgrade all AgentDesk nodes. An older sidecar can reject new Dot requests. Check for registration failure notices before reopening traffic. Check Dot access and a harmless approved job on a test agent before reopening submissions. For rollback, pause submissions, drain accepted work, stop both components and restore the previous sidecar and all AgentDesk nodes together with their previous settings and work disabled. Keep the state and key intact and restrict Dot grants at the identity provider.

[Compare how Pickle and Muse receive tasks, return answers and restrict automation.](design/i11422-external-ai-mcp.design.md#피클과-뮤즈)

## Verification level by service

The optional sidecar needs `ADK_MAILBOX_ENABLED=1` and the [base mailbox settings](../sidecars/remote-agent-mailbox/README.md#run-locally).

Only Dot has completed a live mailbox exchange. Local protocol tests use fake receivers and do not certify other services.

| Service label | Wake | Read and answer | Driver code | Evidence for the external side | Live exchange |
| --- | --- | --- | --- | --- | --- |
| `dot` (default) | Signed MCP Events webhook, at most two retries | MCP tools | Present, off by default | Test-channel event, read and final | First live round trip 2026-12-24, 16:15:44 to 16:18:42 KST (2 min 58 s) |
| `grokbot` | Selected worker runs `grok send` per bot | `grok read` with request and final markers | Desktop gateway, no sidecar registration | Offline mock only | Not verified |
| `pickle` and `pickle-b` | No wake | Phone polls and submits a final or a routine notice | Optional sidecar routes | Local simulation only | Not verified |
| `muse` | No wake | Poll, reply and routine notices | Optional sidecar routes | Local simulation only | Not verified |
| `gemini` | No wake | Hourly MCP pickup and final reply | Existing Gemini grant, opt-in | Local simulation only | Not verified |
| Other configured pickup accounts | No wake | Poll, reply and optional notices | Shared Pickle routes | Local simulation only | Not verified |

Raise a level only after a real read and final in a test channel, and record the date and measured latency.

See the [optional local sidecar](../sidecars/remote-agent-mailbox/README.md) and its [operator approval checklist](design/remote-agent-sidecar-cautions.md#operator-decisions-before-live-use) before considering public exposure, IdP registration or an external account.
