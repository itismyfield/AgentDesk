# Conditional routine triggers

## Scheduled checks

Declare `metadata: {check: {entrypoint: "checks/example.sh"}}` in the QuickJS routine. The executable must resolve to a regular executable file inside the configured root that supplied the script. The server uses that root as the working directory, supplies `HOME` and `PATH=/usr/bin:/bin:/opt/homebrew/bin`, closes stdin, and passes no arguments.

Scheduled runs and manual run-now calls execute the check and pass its result to `tick(ctx)` as `ctx.trigger`. The trigger contains `source: "check"`, `status` (`exited`, `timeout`, or `error`), `exitCode`, `stdout`, `stdoutTruncated`, `stderr`, and `durationMs`. Errors include an `error` code. Text is lossy UTF-8, capped at 4 KiB for stdout and 1 KiB for stderr. At 15 seconds the server kills the process group and allows up to two more seconds for output cleanup. Checks run serially in the scheduled batch. The JS decides whether to `skip`, `agent`, or `complete` even when the command fails.

For example, compare successful stdout with `ctx.checkpoint?.seen` before returning an agent action that records the new value in `checkpoint.seen`. A crash between turn start and checkpoint settlement can repeat the action. This also applies to one-shot routines that use a checkpoint flag.

## Token webhooks

Declare `metadata: {hook: true}` and attach with `"hook": true`. Save `hook.path` from the 201 response to use as the POST URL. The response uses `Cache-Control: no-store`. Reattach to obtain a new token if the original is lost. Use a browser-guard-approved Host and a direct loopback or tailnet connection. The sender uses the issued URL as delivered. Dashboard and CLI users on the tokenless tailnet installation do not enter a server bearer token.

The body limit is 64 KiB. A hook tick receives `source: "hook"`, `deliveryKey`, `deliveryId`, `contentType`, `body`, `text`, and `bytes`. A parsed JSON value appears in `body` and other payloads appear in `text`. This path leaves `next_due_at` intact so the scheduler can still run any pending check. Run history includes the trigger source and status under `discord_log_sections.js_inputs`.

A duplicate delivery returns 200 with `action: "skip"`, `reason: "duplicate_delivery"`, and a null `run_id`. A new delivery while the routine is busy returns 409 with `Retry-After: 60`. The sender must retry that request. Use `Idempotency-Key` or `X-GitHub-Delivery` to distinguish events with identical bodies. With neither header, a matching content type and body count as the same delivery. The server retains the latest 64 accepted keys. A claim consumes its key even if evaluation or agent startup fails. Use a new key to retry such an event explicitly.

## Deployment and rollback

Upgrade eligible scheduler and agent-settlement leaders before enabling conditional routines. A pre-K1 leader cannot supply check inputs or apply the webhook scheduling rule during agent settlement. The token hash and delivery window are stored under `routines.runner.$adk.hook` and are omitted from routine and run responses. Pre-K1 routine settlement only replaces `checkpoint`, and the baseline API cannot replace a runner through PATCH because explicit modes are unavailable. Both writes therefore preserve token state. The top-level checkpoint key `$adk` is reserved.

A rollback can leave the token path in request-rejection warning logs on a pre-K1 receiver. An in-flight tick uses the script loaded at dispatch for metadata and evaluation. During script rollout a receiver or scheduler can briefly select a different version as its loader refreshes. Put the script and executable in place on eligible nodes before switching the sender or retiring the prior check.
