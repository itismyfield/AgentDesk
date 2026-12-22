# Conditional routine triggers

## Scheduled checks

Declare `metadata: {check: {entrypoint: "checks/example.sh"}}` in the QuickJS routine. The executable must resolve to a regular executable file inside the configured root that supplied the script. The server uses that root as the working directory, supplies `HOME` and `PATH=/usr/bin:/bin:/opt/homebrew/bin`, closes stdin, and passes no arguments.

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

Attach the routine with `agent_id`, its locally installed `script_ref`, a schedule (or an explicit next due time), and `wake_on_check: true`. Use `execution_mode: "channel"` for the agent's channel or `"thread"` for a fresh thread. This declaration has no JS tick. Only scheduled execution can run it; the attach API does not accept a shell command and the watch cannot be invoked by run-now or a webhook.

Exit 0 sends the registered prompt and bounded stdout as one input. Exit nonzero means no detection; launch failures, timeout and a signal exit are execution errors. Keep credentials out of stdout: detection output is included in the channel input, not in routine diagnostics. No hash-based repeat suppression or extra decision step is applied.

Set `one_shot: true` to finish on the first committed input and `expires_at` to an RFC 3339 time with an offset to stop without sending at or after that time. The routine shows `pause_reason: "completed"` or `"expired"` and cannot be resumed. An input accepted before the cutoff can still reach its channel afterward. Register a new routine to watch again.

## Token webhooks

Declare `metadata: {hook: true}` and attach with `"hook": true`. Save `hook.path` from the 201 response to use as the POST URL. The response uses `Cache-Control: no-store`. Reattach to obtain a new token if the original is lost. Use a browser-guard-approved Host and a direct loopback or tailnet connection. The sender uses the issued URL as delivered. Dashboard and CLI users on the tokenless tailnet installation do not enter a server bearer token.

The body limit is 64 KiB. A hook tick receives `source: "hook"`, `deliveryKey`, `deliveryId`, `contentType`, `body`, `text`, and `bytes`. A parsed JSON value appears in `body` and other payloads appear in `text`. This path leaves `next_due_at` intact so the scheduler can still run any pending check. Run history includes the trigger source and status under `discord_log_sections.js_inputs`.

A duplicate delivery returns 200 with `action: "skip"`, `reason: "duplicate_delivery"`, and a null `run_id`. A new delivery while the routine is busy returns 409 with `Retry-After: 60`. The sender must retry that request. Use `Idempotency-Key` or `X-GitHub-Delivery` to distinguish events with identical bodies. With neither header, a matching content type and body count as the same delivery. The server retains the latest 64 accepted keys. A claim consumes its key even if evaluation or enqueue fails. Use a new key to retry such an event explicitly.

## Deployment

Put the script and executable on eligible scheduler nodes before enabling the routine or redirecting its webhook sender. An in-flight tick uses the script loaded at dispatch for metadata and evaluation; nodes can briefly pick different versions while loaders refresh. The token hash and delivery window are stored under `routines.runner.$adk.hook` and omitted from routine and run responses.

## Ask the operator and wait for the answer

A tick can stop the routine until the operator answers in the agent's Decision forum:

```js
agentdesk.routines.register({
  name: "Nightly deploy",
  tick(ctx) {
    if (ctx.trigger?.source === "decision") {
      if (ctx.trigger.outcome !== "selected") return { action: "skip", reason: ctx.trigger.outcome };
      return { action: "agent", prompt: `Deploy with option ${ctx.trigger.option_key}` };
    }
    return {
      action: "pause",
      decision: {
        title: "Deploy tonight?",
        context: "Verification passed; the window closes at 02:00.",
        options: [{ label: "Go", key: "go" }, { label: "Reject", key: "reject" }],
        expiresAt: "2026-12-23T02:00:00+09:00",
      },
    };
  },
});
```

`decision` needs a routine with `agent_id`, a `title`, two to five `options` and an `expiresAt` in the future (RFC 3339). Options follow the Decision ask rules (`label`, optional `key`, `detail` and `recommendation_percent`; 1,400 UTF-16 units in total). A broken rule fails the run like any invalid action. The request, its link to the run and the routine's `pause_reason: "decision"` commit together; a rejected checkpoint or an expired routine stores no request. The Decision worker posts the request to the forum of the agent's primary channel.

Routine upkeep settles the wait on its next pass (a selection wakes it at once) and again after a restart:

- A selected option ends the waiting run as `succeeded` and makes the routine due now.
- The reserved option key `reject`, a passed `expiresAt` without a selection and a forum post Discord definitively refused end the waiting run as `skipped` with `result.reason` `decision_rejected`, `decision_expired` or `decision_post_failed`. The routine returns to `enabled` on its schedule; without a schedule it waits for a manual run.
- A selection committed before the deadline is processed wins over expiry.
- If an operator paused or resumed the routine meanwhile, or a later run exists, only the old run ends and the routine is left as it is.

The next ticks receive `ctx.trigger = {source: "decision", outcome, option_key, label, request_id}` with `outcome` `selected`, `rejected`, `expired` or `post_failed` (`option_key` and `label` only when an option was chosen) instead of a check result, until one run ends as `succeeded`, `skipped` or `paused`. A failed or interrupted tick therefore sees the answer again. Hook-started runs keep their hook payload. A routine waiting for a decision is not reported as stale-paused.
