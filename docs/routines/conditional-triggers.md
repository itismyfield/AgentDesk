# Conditional routine triggers

## Scheduled checks

Declare `metadata: {check: {entrypoint: "checks/example.sh"}}` in the QuickJS routine. The executable must resolve to a regular executable file inside the configured root that supplied the script. The server uses that root as the working directory, supplies `HOME` and `PATH=/usr/bin:/bin:/opt/homebrew/bin`, closes stdin, and passes no arguments.

Scheduled runs and manual run-now calls execute the check and pass its result to `tick(ctx)` as `ctx.trigger`. The trigger contains `source: "check"`, `status` (`exited`, `timeout`, or `error`), `exitCode`, `stdout`, `stdoutTruncated`, `stderr`, and `durationMs`. Errors include an `error` code. Text is lossy UTF-8, capped at 4 KiB for stdout and 1 KiB for stderr. At 15 seconds the server kills the process group and allows up to two more seconds for output cleanup. Checks run serially in the scheduled batch. The JS decides whether to `skip`, `agent`, or `complete` even when the command fails.

For example, compare successful stdout with `ctx.checkpoint?.seen` before returning an agent action that records the new value in `checkpoint.seen`. A crash between turn start and checkpoint settlement can repeat the action. This also applies to one-shot routines that use a checkpoint flag.
