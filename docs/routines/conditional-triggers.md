# Conditional routine triggers

## Names and descriptions

`agentdesk routine add --script-ref terms.js --schedule '0 9 * * *' --execution-mode script --name '용어 정리' --description '매일 아침 9시에 새 용어 세 개와 뜻을 기록해요.'` registers a routine. An interactive terminal prompts for missing Korean text. Supply both options in scripts. Use `--test` to group a routine with tests. Test routines still run on schedule.

The initial name supplies `ctx.routine.name` and the instruction for a built-in watch. A later `PATCH /api/routines/{id}` with `name`, `description` or `is_test` changes only the display. For example, send `{"description":"평일 오후 3시에 오늘 올라온 알림장을 확인해요."}` to edit just the description. Send `{"description":null}` to use the loaded script's Korean `metadata.description`. Omitted fields retain their values.

## Scheduled checks

Declare `metadata: {check: {entrypoint: "checks/example.sh"}}` in the QuickJS routine. The executable must resolve to a regular executable file inside the configured root that supplied the script. The server uses that root as the working directory, supplies `HOME` and `PATH=/usr/bin:/bin:/opt/homebrew/bin`, and passes no arguments. With optional `check_input`, stdin contains compact JSON (at most 2 KiB) followed by EOF. Otherwise stdin is closed.

Scheduled runs and manual run-now calls execute the check and pass its result to `tick(ctx)` as `ctx.trigger`. The trigger contains `source: "check"`, `status` (`exited`, `timeout`, or `error`), `exitCode`, `stdout`, `stdoutTruncated`, `stderr`, and `durationMs`. Errors include an `error` code. Text is lossy UTF-8, capped at 4 KiB for stdout and 1 KiB for stderr. At 15 seconds the server kills the process group and allows up to two more seconds for output cleanup. Checks run serially in the scheduled batch. The JS decides whether to `skip`, `agent`, or `complete` even when the command fails.

For example, compare successful stdout with `ctx.checkpoint?.seen` before returning an agent action that records the new value in `checkpoint.seen`. For an Agent action, the checkpoint and the single outbox input commit together. An enqueue failure does not save the proposed checkpoint. Do not use a committed checkpoint as proof that Discord accepted the post or that the agent replied.

### Check windows and one Agent action per window

Set `metadata.check.window` to limit scheduled and manual checks to the listed weekdays and hours in KST (UTC+09:00). Use `Mon` through `Sun` and 24-hour `HH:MM` values. The start is inclusive and the end is exclusive. An end earlier than the start is on the following day, and `days` selects the day on which that window starts. An invalid window, including equal start and end, produces a `check_window_invalid` skip. An omitted window allows checks at any time.

Set `metadata.check.oncePerWindow: true` with a window to stop checks for its remaining duration after an Agent input is queued. This option defaults to `false`. The routine commits the outbox input, detection ID, and window end (`checkpoint.$adk.quiet_until`) together. If enqueue fails, the proposed detection ID and quiet period are not committed. A later Discord delivery failure does not undo the committed quiet period. When there is nothing to send, return `skip` from the script rather than asking an agent to reply with `NO_REPLY`.

An explicit checkpoint PATCH, including `checkpoint: null`, replaces the script checkpoint and preserves the engine-owned quiet period until its original end. The server records a `check_window_closed` or `quiet_until` skip without starting the check process. In the next open window the check runs again, so the script should still compare the detection ID with the saved checkpoint. The server reserves `$adk` and omits it from `ctx.checkpoint`.

```js
agentdesk.routines.register({
  name: "New alert",
  metadata: {
    description: "평일 오전 9시부터 오후 6시 전까지 새 알림을 확인해요.",
    check: {
      entrypoint: "checks/new-alert.sh",
      window: { days: ["Mon", "Tue", "Wed", "Thu", "Fri"], start: "09:00", end: "18:00" },
      oncePerWindow: true,
    },
  },
  tick(ctx) {
    if (ctx.trigger?.exitCode !== 0) return { action: "skip", reason: "check_failed" };
    const seen = ctx.trigger.stdout.trim();
    if (!seen || seen === ctx.checkpoint?.seen) return { action: "skip", reason: "same_detection" };
    return { action: "agent", prompt: `Review alert ${seen}`, checkpoint: { seen } };
  },
});
```

## Wake an agent when a command succeeds

Install a declaration and its executable on the agent's execution node and any node its existing input policy can fail over to:

```js
agentdesk.routines.register({
  name: "Watch for a new result",
  metadata: {
    check: {
      wake_on_check: true,
      entrypoint: "checks/new-result.sh",
      prompt: "Review the detected result.",
    },
  },
});
```

Attach the routine with `agent_id`, its locally installed `script_ref`, a schedule (or an explicit next due time), and `wake_on_check: true`. Use `execution_mode: "channel"` for the agent's channel or `"thread"` for a fresh thread. This declaration has no JS tick. The check runs through scheduled execution. For an enabled watch resting after a user stop, an authorized run-now request can release the rest and queue the next scheduled check immediately; it does not execute the check directly. The attach API does not accept a shell command, and a webhook cannot run the watch.

Exit 0 sends the registered prompt and bounded stdout as one input. Exit nonzero means no detection; launch failures, timeout and a signal exit are execution errors. Keep credentials out of stdout: detection output is included in the channel input, not in routine diagnostics. No hash-based repeat suppression or extra decision step is applied.

Set `one_shot: true` to finish on the first committed input and `expires_at` to an RFC 3339 time with an offset to stop without sending at or after that time. The routine shows `pause_reason: "completed"` or `"expired"` and cannot be resumed. An input accepted before the cutoff can still reach its channel afterward. Register a new routine to watch again.

## Schedule an agent prompt without a script

Use `POST /api/routines` with `prompt` (nonblank, up to 8 KiB UTF-8), `agent_id`, and either `next_due_at` or `schedule`. Without `schedule` the prompt always runs once, even with `one_shot: false`. To turn a repeating prompt into a single run, PATCH `schedule: null` together with `next_due_at`; clearing `schedule` alone also clears the due time, so nothing runs automatically. A run already in progress keeps the definition it started with. The default mode is `channel`, and the default name is a short first line of the prompt. The prompt is passed to the existing agent input route, not executed as a shell command. Omit `script_ref`, `runner`, `check_input`, `wake_on_check`, `hook`, and script mode.

```json
{"agent_id":"example-agent","prompt":"Review my notes","next_due_at":"2027-01-15T09:00:00+09:00","one_shot":true}
```

```json
{"agent_id":"example-agent","prompt":"Remind me to stretch","schedule":"@every 2h","one_shot":true}
```

```json
{"agent_id":"example-agent","prompt":"Summarize my notes","schedule":"30 9 * * 1-5"}
```

```json
{"agent_id":"example-agent","prompt":"Review my checklist","schedule":"@every 10m","provider":"antigravity","execution_mode":"thread"}
```

These are separate requests: a specified time once, two hours from registration once, weekdays at 09:30 in the routine timezone, and every ten minutes. Set `provider` to choose another registered provider channel of the agent; a missing requested channel is rejected with 422. With `thread` the parent is that provider's channel. Omit `provider` for the primary channel. An existing conversation receives the prompt and an absent session is started by the normal channel input path. `run-now` uses the same claimed path; one-shot routines finish when an input is accepted.

## Built-in watches

Use `POST /api/routines` with a scheduled check. Choose a name that tells the agent what to do when the condition holds. The name becomes the prompt. For “whenever it changes”, omit `one_shot` or set it to false. For “just once”, set it to true. For “stop telling me”, list routines in the requesting channel and detach the matching ID as shown below.

```json
{
  "agent_id": "example-agent",
  "name": "Review the changed notice",
  "script_ref": "builtin/watch-web",
  "execution_mode": "channel",
  "schedule": "@every 5m",
  "wake_on_check": true,
  "one_shot": true,
  "expires_at": "2027-01-10T18:00:00+09:00",
  "check_input": {"url":"https://example.com/notice","expect":{"changed":true}}
}
```

| Script | Example check_input | When the watch fires |
| --- | --- | --- |
| `builtin/watch-web` | `{"url":"https://example.com/notice","expect":{"status":200}}` | The final status matches. Alternatively use `{"contains":"published"}` for a substring or `{"changed":true}` when the body differs from the last accepted change (initially the registration hash). |
| `builtin/watch-build` | `{"repo":"example/project","run_id":123}` | One shot: this run completes. Repeating: supply `{"repo":"example/project","workflow":"ci.yml"}` instead. Add `"branch":"main"` to watch one head branch and `"failures_only":true` to report only `failure`, `timed_out` and `startup_failure`; other completed runs, including cancelled and skipped ones, are marked as seen without a report. Each completed run attempt in the latest 50 runs is eligible once, including failures. Runs already complete at registration are not reported. One result is delivered per check, oldest run ID first, even if a newer run finished before it. Results outside the 50-run window cannot be recovered. Authenticate the node's `gh` CLI and make it available on PATH. |
| `builtin/watch-mail` | `{"from_contains":"example.org","subject_contains":"release"}` | The configured checker finds a matching message after the optional RFC 3339 `after` timestamp, which defaults to registration time. |

All checks have a 15-second limit. Web requests require public HTTPS without credentials. Each redirect is checked again. Body checks require a successful response of at most 2 MiB. A change to a visitor count or timestamp alone can trigger a change alert. A failed baseline read rejects registration with HTTP 422, except that a repeating status or substring watch treats a page it cannot connect to, or that sends no response in time, as not matching. Such a watch can be created while the site is down and fires when the site comes back. Until then `last_result` in the creation response and in `GET /api/routines`, and `notice` in `GET /api/automations`, say `지금은 접속되지 않아요.` Check the URL with the requester if you see it. An outage of the node's own network counts the same way. A substring watch still fails on an HTTP error status. When a check cannot read the page, the failed run keeps a short reason such as `웹 페이지를 열 수 없어요. (HTTP 403)` in `error` and `result_json.reason`, without the query string or the page body. New repeating status and substring watches remember the registration result: they fire only when the condition changes from false to true. Older registrations without this initial result keep firing on every matching tick. Changes that occur and disappear entirely between checks cannot be seen.

Set `AGENTDESK_WATCH_MAIL_COMMAND` to an absolute executable path on the registering node and every eligible execution node. The command receives the normalized JSON on stdin, inherits the node environment and manages its own credentials. Exit 0 indicates a match, 1 indicates no match and 75 or another unexpected code indicates failure. Missing configuration rejects registration with HTTP 422 and `mail_not_connected`. Keep credentials out of check inputs. A repeating checker receives `after` (UTC time) and `after_id` (empty at registration). On exit 0 it must print exactly one JSON line, for example `{"received_at":"2027-01-01T04:55:00Z","id":"message-02"}`, identifying the oldest matching message strictly after that pair. Sort by instant, then by case-sensitive ID in byte order. The server rejects a missing, invalid or non-advancing cursor, without alerting. One-shot checks still accept empty output. Never print the sender, subject, message body or credentials.

Repeating built-ins use `routine:{id}:seq:{sequence}`. An accepted interrupted or failed run advances its saved checkpoint without resending, and a retry in `thread` mode reuses the thread of the same sequence; an unknown receipt waits for the original node. One-shot inputs use `routine:{id}:once`. After an interrupted delivery, the next tick checks the previous node and recorded channel or thread before evaluating the condition. The authenticated node lookup uses `GET /api/routines/runs/{run}/receipt`. A missing response leaves `delivery_unconfirmed` and defers delivery. An accepted turn consumes the watch even when that turn later fails. Drain outstanding one-shot executions before switching from a server that used run-specific origins.

## List and stop automations

Pass `requester_channel_id` when an agent turn registers a routine. It must be a channel or thread of `agent_id`. The server records the person whose turn is running there. In `channel` mode it is also the delivery target, and an omitted `provider` becomes the provider of that channel. An explicit `provider` of another channel keeps its own registered channel. Set `delivery_channel_id` to another channel or thread of the agent to deliver elsewhere. For a request made in a thread, registration, pause, resume, removal and failure notices stay in that thread even when the reminder itself has a different destination. The reminder goes to the currently registered channel if Discord returns 404 or confirms that the target is no longer a thread under that channel. Other lookup errors never send the reminder to the parent. A 403 ends the attempt. Timeouts and 5xx responses keep the same due time for retry. A registration without `requester_channel_id` has no known requester.

For a specific reminder, use `GET /api/routines?agent_id=ID&caller_channel_id=123` during the active Discord turn. Use the full routine ID with `POST /api/routines/{id}/detach?agent_id=ID&caller_channel_id=123` to cancel it and clear the next due time. Use `POST /api/routines/{id}/pause?agent_id=ID&caller_channel_id=123` to keep that time for resumption. To resume, send `POST /api/routines/{id}/resume?agent_id=ID&caller_channel_id=123` with `{}`. If both the schedule and next due time are absent, ask when to run it and send that time, for example `{"next_due_at":"2027-01-15T09:00:00+09:00"}`.

The list and all three operations check the recorded agent, channel or thread, and requester. The registered owner can also manage reminders without a recorded requester in the original channel or thread. A bot turn without an identified user can list, pause and resume its agent’s own userless registrations there. A bot turn without an identified user can cancel only its agent’s own userless registrations in the same thread. Keep the scope parameters if a request fails.

On creation, `post_prompt` defaults to `false` for one-shot prompts of 80 characters or fewer after trimming and to `true` otherwise. Set it to `true` to use the routine name on the Discord card. With `false`, a one-shot prompt uses the title `알림`. The agent receives the full input either way.

`GET /api/automations` lists watches, schedules, routines, delegations, running turns and queued inputs of every node. `complete: false` means a node in `sources` did not answer. Add `caller_channel_id` and `requester=me` to see only what the person behind the current turn started.

```json
{"action":"stop","scope":"requester","caller_channel_id":"123"}
```

Send this body to `POST /api/automations/control` to stop all of it, or use `"scope":"item"` with an `id` from the list. Watches and schedules end. Recurring routines pause. The calling turn is kept. A stopped delegation no longer wakes its requester for `next_check_at`. HTTP 207 means some results are `failed` or `unconfirmed`; send the same request again. A repeated request checks an open input admission again.

### Stop everything at once

```json
{"action":"stop","scope":"all","reason":"maintenance"}
```

On the host, use the configured local Full-server API: `agentdesk api POST /api/automations/control '{"action":"stop","scope":"all","reason":"maintenance"}'`. To resume, send `agentdesk api POST /api/automations/control '{"action":"resume","scope":"all"}'`. The dashboard’s Routines page offers the same **Stop everything** and **Resume everything** actions. Only a local process, the dashboard opened on this host or a holder of the server token may do this. A `caller_channel_id` is refused.

The stop is one row in the database that every node reads. A node that was off reads it when it starts. While it is there:

- Each node interrupts its running turns once. They are not run again.
- Queued inputs, new messages and Decision answers are stored and wait.
- Due routines and watches keep their due time and are not claimed. Project items start no run and call no tool. A tool that is already running finishes.

After resume, waiting inputs and answers are delivered once, and an overdue routine or watch runs once however many rounds it missed. Items that were paused or ended before stay that way. `GET /api/automations` shows the stop in `global_stop`.

A manual `run-now` and a webhook still run their script during a stop. The agent turn they ask for waits in the queue.

The caller channel narrows a request, but it does not authenticate a person. Anyone who holds the API token can act as the operator. Do not give the token to users who must not see or stop each other's work.

## Wait for a decision

Return `pause` with `decision` to ask the operator and stop until they answer. Omitting `recipient` posts only in the Decision forum:

```js
tick(ctx) {
  if (ctx.trigger?.source === "decision") {
    if (ctx.trigger.outcome !== "selected") return { action: "skip", reason: "not_approved" };
    return { action: "agent", prompt: `Continue with ${ctx.trigger.option_key}` };
  }
  return {
    action: "pause",
    decision: {
      title: "Ship build 42?",
      context: "Tests pass. Shipping restarts the service once.",
      options: [{ label: "Ship", key: "ship" }, { label: "Do not ship", key: "reject" }],
      expiresAt: new Date(Date.parse(ctx.now) + 6 * 3600 * 1000).toISOString(),
    },
  };
}
```

`title`, `context`, `options` and `expiresAt` are required, and `expiresAt` must be in the future. Options follow the `POST /api/decisions` rules: two to five, distinct names, optional `key`, `detail` and `recommendation_percent`, and the same 1,400-unit limit on the whole question. The option key `reject` means rejection. The routine needs an agent, whose selected channel determines the decision audience. To send a private decision only to the configured owner, include `recipient: { dm_only: "owner" }` inside `decision`. A registered recipient ID is also accepted in `dm_only`; a plain recipient ID keeps the forum-only delivery. An invalid question, unregistered recipient, or unavailable owner fails the run and stores no request. A failed private DM is never redirected to the forum.

The request and the pause commit together. While waiting, the routine has `pause_reason: "decision"` and raises no long-pause alert. The wait ends as follows:

| Outcome | Waiting run | Routine |
|---|---|---|
| `selected` | `succeeded` | enabled and due immediately |
| `rejected` (key `reject`, or closed without a choice) | `skipped`, `result_json.reason` `decision_rejected` | enabled on its normal schedule |
| `expired` | `skipped`, `decision_expired` | enabled on its normal schedule |
| `post_failed` (Discord refused the post) | `skipped`, `decision_post_failed` | enabled on its normal schedule |

A choice committed before the expiry is processed wins, even past `expiresAt`. A routine without a schedule waits for a manual run after any outcome except `selected`.

The next scheduled or manual tick receives `ctx.trigger` with `source: "decision"`, `outcome`, `option_key`, `label` and `request_id`. `option_key` and `label` are null when nothing was chosen. That tick does not run the declared check. The answer is given again until a tick that received it ends as `succeeded`, `skipped` or `paused`, so an interrupted or failed tick does not lose it. Webhook runs neither receive nor consume it. If an operator pauses or resumes the routine during the wait, the answer ends only the waiting run and leaves the routine as the operator set it; an answer that arrives after a later tick has finished is recorded but not delivered.

## Token webhooks

Declare `metadata: {hook: true}` and attach with `"hook": true`. Save `hook.path` from the 201 response to use as the POST URL. The response uses `Cache-Control: no-store`. Reattach to obtain a new token if the original is lost. Use a browser-guard-approved Host and a direct loopback or tailnet connection. The sender uses the issued URL as delivered. Dashboard and CLI users on the tokenless tailnet installation do not enter a server bearer token.

The body limit is 64 KiB. A hook tick receives `source: "hook"`, `deliveryKey`, `deliveryId`, `contentType`, `body`, `text`, and `bytes`. A parsed JSON value appears in `body` and other payloads appear in `text`. This path leaves `next_due_at` intact so the scheduler can still run any pending check. Run history includes the trigger source and status under `discord_log_sections.js_inputs`.

A duplicate delivery returns 200 with `action: "skip"`, `reason: "duplicate_delivery"`, and a null `run_id`. A new delivery while the routine is busy returns 409 with `Retry-After: 60`. The sender must retry that request. Use `Idempotency-Key` or `X-GitHub-Delivery` to distinguish events with identical bodies. With neither header, a matching content type and body count as the same delivery. The server retains the latest 64 accepted keys. A claim consumes its key even if evaluation or enqueue fails. Use a new key to retry such an event explicitly.

## Deployment

Put the script and executable on eligible scheduler nodes before enabling the routine or redirecting its webhook sender. An in-flight tick uses the script loaded at dispatch for metadata and evaluation; nodes can briefly pick different versions while loaders refresh. The token hash and delivery window are stored under `routines.runner.$adk.hook` and omitted from routine and run responses.
