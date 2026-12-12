# Conditional routine triggers

## Scheduled checks

Declare `metadata: {check: {entrypoint: "checks/example.sh"}}` in the QuickJS routine. The executable must resolve to a regular executable file inside the configured root that supplied the script. The server uses that root as the working directory, supplies `HOME` and `PATH=/usr/bin:/bin:/opt/homebrew/bin`, closes stdin, and passes no arguments.

Scheduled runs and manual run-now calls execute the check and pass its result to `tick(ctx)` as `ctx.trigger`. The trigger contains `source: "check"`, `status` (`exited`, `timeout`, or `error`), `exitCode`, `stdout`, `stdoutTruncated`, `stderr`, and `durationMs`. Errors include an `error` code. Text is lossy UTF-8, capped at 4 KiB for stdout and 1 KiB for stderr. At 15 seconds the server kills the process group and allows up to two more seconds for output cleanup. Checks run serially in the scheduled batch. Exit codes 0 and 2 reach `tick(ctx)`; use 2 to report no detection. Other exits, signals, timeouts, and entrypoint errors record a `check_failed` skip with the bounded check result and consecutive failure count. The next eligible tick retries on the existing schedule or through run-now. After three consecutive failures the server records `check_failure_cap` without starting another check. A successful check resets the count. After repairing a capped check, pause and resume the routine to reset the count. Check failures are recorded in run history without Discord warnings.

### Decision, one-shot execution, and expiry

| Script metadata | Behavior |
| --- | --- |
| `gate: {question: "Does the check report an incident?"}` | When JS proposes an Agent action, the server asks Gemini Decisions this yes/no question using check stdout or the webhook body. The run records the answer, confidence, and probabilities. A no records `gate_no`; disabled policy, missing or invalid answers, and provider errors record `gate_unavailable`. Both skip the turn. Only send detection content suitable for Gemini. |
| `once: true` | The first confirmed Agent turn pauses the routine with reason `once_completed`. A queued input can still be rejected or withdrawn before dispatch. In that case the one-shot remains available. Create a new routine definition to start a new one-shot. |
| `expiresAt: "2027-01-01T00:00:00Z"` | RFC 3339 deadline. At or after this instant, new runs record `expired` without checking or starting a turn. The same deadline limits initial and recovered owner admissions and the first key, including deferred starts. A turn already handed off may finish and settle its checkpoint. |

The server hashes the exact check stdout bytes with SHA-256. An Agent action with truncated stdout records `detection_truncated` instead of opening a turn. The in-flight run holds the candidate hash until the turn starts. A confirmed start saves it in `checkpoint.$adk.detection_hashes`. A repeat records `duplicate_detection`, even after another detection, checkpoint replacement, or restart. A confirmed refusal or withdrawal leaves the detection eligible. When delivery remains unconfirmed, the previous run blocks another submission of that detection or one-shot. Keep stdout stable for the same detection and use the script checkpoint for application state. The separate webhook delivery key handles webhook replay.

### Check windows and one Agent action per window

Set `metadata.check.window` to limit scheduled and manual checks to the listed weekdays and hours in KST (UTC+09:00). Use `Mon` through `Sun` and 24-hour `HH:MM` values. The start is inclusive and the end is exclusive. An end earlier than the start is on the following day, and `days` selects the day on which that window starts. An invalid window, including equal start and end, produces a `check_window_invalid` skip. An omitted window allows checks at any time.

Set `metadata.check.oncePerWindow: true` with a window to stop checks for its remaining duration after an Agent turn settles with a transcript, including a no-reply transcript. This option defaults to `false`. The routine stores the window end as `checkpoint.$adk.quiet_until` alongside the detection ID in the same settlement. A terminal `empty_response` saves the detection ID and leaves the window available. Failed runs and commands consumed before turn submission leave the window available and do not save the proposed detection ID. An explicit checkpoint PATCH, including `checkpoint: null`, replaces the script checkpoint and preserves the engine-owned quiet period until its original end. The server records a `check_window_closed` or `quiet_until` skip without starting the check process. In the next open window the check runs again. The server suppresses previously confirmed check hashes when JS proposes an Agent action. The server reserves `$adk` and omits it from `ctx.checkpoint`.

```js
agentdesk.routines.register({
  name: "New alert",
  metadata: {
    gate: { question: "Does this output describe a new actionable alert?" },
    expiresAt: "2027-01-01T00:00:00Z",
    check: {
      entrypoint: "checks/new-alert.sh",
      window: { days: ["Mon", "Tue", "Wed", "Thu", "Fri"], start: "09:00", end: "18:00" },
      oncePerWindow: true,
    },
  },
  tick(ctx) {
    if (ctx.trigger?.exitCode !== 0) return { action: "skip", reason: "check_failed" };
    const seen = ctx.trigger.stdout.trim();
    if (!seen) return { action: "skip", reason: "no_detection" };
    return { action: "agent", prompt: `Review alert ${seen}`, checkpoint: { seen } };
  },
});
```

## Routine API

Put the QuickJS file and executable in the configured script root of the execution node before attaching the definition. Define `check`, `gate`, `once`, and `expiresAt` in the script's metadata. The API attaches the file using `script_ref` and controls its schedule and placement.

| Request | Use |
| --- | --- |
| `POST /api/routines` | Attach a definition, for example `{"script_ref":"new-alert.js","agent_id":"ops","execution_node":"worker-a","schedule":"@every 300s"}`. |
| `GET /api/routines` and `GET /api/routines/{id}` | Read attached routines, status, scheduling, and checkpoint. |
| `GET /api/routines/{id}/runs` | Read `result_json` for skips, failure counts, and denied or unavailable gate results. A positive verdict is pinned in `run_spec.gate`. |
| `POST /api/routines/{id}/pause` and `POST /api/routines/{id}/resume` | Suspend future claims or restore a paused routine and reset its check failure count. |
| `POST /api/routines/{id}/detach` then `DELETE /api/routines/{id}` | Detach and delete the definition and its run history after in-flight work closes. For owned routines, provide matching caller agent scope. |

See `GET /api/docs/automation/routines` for endpoint fields and responses.

## Token webhooks

Declare `metadata: {hook: true}` and attach with `"hook": true`. Save `hook.path` from the 201 response to use as the POST URL. The response uses `Cache-Control: no-store`. Reattach to obtain a new token if the original is lost. Use a browser-guard-approved Host and a direct loopback or tailnet connection. The sender uses the issued URL as delivered. Dashboard and CLI users on the tokenless tailnet installation do not enter a server bearer token.

The body limit is 64 KiB. A hook tick receives `source: "hook"`, `deliveryKey`, `deliveryId`, `contentType`, `body`, `text`, and `bytes`. A parsed JSON value appears in `body` and other payloads appear in `text`. This path leaves `next_due_at` intact so the scheduler can still run any pending check. Run history includes the trigger source and status under `discord_log_sections.js_inputs`.

A duplicate delivery returns 200 with `action: "skip"`, `reason: "duplicate_delivery"`, and a null `run_id`. A new delivery while the routine is busy returns 409 with `Retry-After: 60`. The sender must retry that request. Use `Idempotency-Key` or `X-GitHub-Delivery` to distinguish events with identical bodies. With neither header, a matching content type and body count as the same delivery. The server retains the latest 64 accepted keys. A claim consumes its key even if evaluation or agent startup fails. Use a new key to retry such an event explicitly.

## Deployment and rollback

Upgrade eligible scheduler and agent-settlement leaders before enabling conditional routines. Leaders built before this change lack server admission checks for hashes, expiry, and one-shot metadata. A pre-K1 leader cannot supply check inputs or apply the webhook scheduling rule during agent settlement. The token hash and delivery window are stored under `routines.runner.$adk.hook` and are omitted from routine and run responses. Pre-K1 routine settlement only replaces `checkpoint`, and the baseline API cannot replace a runner through PATCH because explicit modes are unavailable. Both writes therefore preserve token state. The top-level checkpoint key `$adk` is reserved.

A rollback can leave the token path in request-rejection warning logs on a pre-K1 receiver. An in-flight tick uses the script loaded at dispatch for metadata and evaluation. During script rollout a receiver or scheduler can briefly select a different version as its loader refreshes. Put the script and executable in place on eligible nodes before switching the sender or retiring the prior check.
