# Routine runtime reliability: boot grace, input enqueue, failure alerts

## Keys (`routines:` in `agentdesk.yaml`)

| Key | Default | Meaning |
|---|---|---|
| `startup_grace_secs` | `120` | For this many seconds after the routine runtime boots, due routines are not claimed. Expired-lease run recovery keeps going. A slot missed during the grace stays due (`next_due_at` in the past) and is claimed **once** when the grace ends; missed slots never queue up because a routine holds at most one in-flight run. `0` disables the grace. |
| `max_consecutive_failures` | `3` | When a routine's consecutive `failed` runs reach exactly this count, one actionable alert (`routine-runtime` / `routine_consecutive_failures`) goes to the routine's log thread, or the agent's primary channel when it has no thread. In channel mode, only consecutive pre-delivery failures (no stored `result_json.delivery`) count, and the alert goes to the routine's selected input channel without creating a thread. Further failures in the same streak stay quiet; any non-failed terminal run (`succeeded`, `skipped`, `paused`) resets the streak. `interrupted` runs (restart recovery) neither extend nor reset it. `0` disables the alert. |

`startup_grace_secs` is hot-reloadable, whereas `max_consecutive_failures` requires a restart for consistent behavior because manual and hook runs read boot configuration. The alert is independent of the pause knobs:
`failure_pause_auto_resume_secs: 0` only means "do not auto-pause on terminal failure", and
`stale_paused_alert_secs: 0` only disables the long-paused reminder. Neither silences the
consecutive-failure alert.

## Agent input

An agent action enqueues one Announce input to the agent's primary channel (`channel`)
or to a new public thread for that run (`thread` or an omitted mode). The target uses
ordinary Discord intake and its channel settings. Each thread-mode run creates a new
thread, including a routine whose omitted mode previously reused a persistent
conversation. The new thread's normal intake can create a separate Git worktree.
Do not assume that an agent sees uncommitted files from the previous routine's
working directory. Use the check script for local filesystem work; it still runs
from its configured routine root.

The input must fit in one Discord message: at most 2,000 UTF-16 code units including
any required bot mention. Longer prompts fail rather than becoming attachments.
Use `skip` in the routine script when there is nothing to send; `NO_REPLY` is not
a routine-specific quiet control on the ordinary Discord path.

The routine records success as **input queued**, not as a provider response or completed
delivery. The input, run outcome, checkpoint and any once-per-window suppression are
committed together. If the checkpoint uses `checkpointAfterDelivery`, that existing
key now advances when the input is queued, not when a response is delivered.
Direct command runners are no longer supported. QuickJS routines can still use
`script` mode without enqueuing agent input.

## Isolated verification

Set `features.routines` to `true` in the test instance's explicit profile. Preparation
places `routine-input-probe.js` in that instance's private routine directory without
scheduling it. Attach the script to the desired test agent with `execution_mode` set
to `thread` or `channel`, then use run-now. Verify the queued result separately from
the actual Discord input and reply. The switch defaults to off.
