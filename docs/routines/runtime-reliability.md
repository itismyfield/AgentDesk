# Routine runtime reliability: boot grace, input enqueue, failure alerts

## Keys (`routines:` in `agentdesk.yaml`)

| Key | Default | Meaning |
|---|---|---|
| `startup_grace_secs` | `120` | For this many seconds after the routine runtime boots, due routines are not claimed. Expired-lease run recovery keeps going. A slot missed during the grace stays due (`next_due_at` in the past) and is claimed **once** when the grace ends; missed slots never queue up because a routine holds at most one in-flight run. `0` disables the grace. |
| `max_consecutive_failures` | `3` | When the threshold is greater than 1 and the failure streak reaches it exactly, the run-notice policy adds a consecutive-failure alert (in addition to a possible first-failure notice). The **requesting thread** takes precedence when present; other thread-mode runs prefer their input thread and use the existing log target fallback when needed. Channel-mode counts eligible pre-delivery failures, retried failures and the qualifying current paused run; the selected input channel receives the alert. Runs still due for retry are excluded. A `succeeded`, `skipped` or `paused` run resets the streak; `interrupted` leaves it unchanged. `0` disables the consecutive-failure alert, not individual run attention notices. |

`startup_grace_secs` is hot-reloadable, whereas `max_consecutive_failures` requires a restart for consistent behavior because manual and hook runs read boot configuration. The alert is independent of the pause knobs:
`failure_pause_auto_resume_secs: 0` only means "do not auto-pause on terminal failure", and
`stale_paused_alert_secs: 0` only disables the long-paused reminder. Neither silences the
consecutive-failure alert.

## Agent input

The execution loop wakes for the next due time while capacity remains. Each scheduled claim uses one place in the `max_due_per_tick` budget for `tick_interval_secs`. A failed reminder that is still due must wait that interval before this worker tries it again. Other reminders can use the remaining capacity.

In channel mode, the reminder goes to the currently registered channel if Discord returns 404 or confirms that the target has a different parent or no thread parent. A one-shot reminder completes when that input is accepted. Registration, manual pause, resume and removal are reported by the command or API response; they do not send separate lifecycle log messages. Run failure, paused-run and stale-paused notices are selected by the existing attention-target policy.

Other lookup errors never redirect the reminder. A 4xx response such as 403 ends the attempt and follows the normal failure pause policy. With automatic pausing disabled, recurring reminders advance to the next occurrence and a scheduled reminder with no recurrence clears the missed due time. Timeouts and 5xx responses keep the original due time. Each retry leaves a failed run in history. A run with another retry scheduled does not post a run notice. Once retries are exhausted, the run-notice policy permits a first failure or an exactly-threshold consecutive-failure notice, subject to its card and attention-target policy. See `RoutineDiscordLogger::post_run_notice` and `log_stale_paused`.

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
