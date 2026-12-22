# Routine decision wait (#8211, #9020)

Written against `e2a2e34d71`. A routine run that returns `pause` with `decision`
stores a Decision request and waits. The model covers the request, the run, the
routine, two settling workers, one restart and an operator who resumes early.

The code is `src/services/routines/store/recovery.rs` (`close_run_guarded` stores
the request with the pause), `src/services/routines/store/decision_wait.rs`
(`settle_decision_waits`, `decision_answer`) and `end_if_decided` in
`src/db/decisions/discussion.rs`, which locks the request row and then rereads the
choice in a second statement.

| Config | Expected result |
|---|---|
| Fixed | No violation. Every wait ends, and its answer reaches exactly one finished tick. |
| SplitAsk | Pausing before the request is stored leaves a wait nothing can end. |
| StaleExpiry | An expiry decided before the lock overwrites a choice committed meanwhile. |
| DoubleResume | Settling a run that is no longer paused resumes the routine twice. |

A refused forum post ends like an expiry and is not a separate state. The model
does not cover a second question or a webhook run between the answer and its tick.
If an operator resumes early and a tick finishes before the answer, the code
settles the old run and does not deliver the late answer.
