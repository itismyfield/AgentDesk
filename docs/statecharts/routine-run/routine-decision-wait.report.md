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

## Screen wait (#9014)

The screen configuration uses a separate finite specification of the same
routine boundary. It models two generations of one run, two independent
completion workers, good and incorrect references, the first viewer, one
restart, link expiry, optional routine expiry and the durable checkpoint.
A normal decision wait and a normal handoff have separate result routes.
A link lost after a successful bind cannot be recreated by an old completion.
An unbound wait can still receive its first valid link. Only the routine
deadline can expire a committed ready run. The executor claims the same run
with its saved checkpoint, and either finishes or interrupts it without
automatic re-execution of a claimed lease.

The model treats an authorized device cookie, the tuple's run ID and the
pinned agent as caller preconditions of a recorded completion. The reference
and generation are separately compared; a wrong reference even in the
current generation does not authorize completion. No URL, cookie or
capture data is part of this state. Time and durable upkeep are weakly fair
separately from the placed executor. The finite model does not require a
human to complete a screen; if no completion occurs, time and upkeep end the
wait. Fairness assumes a functioning eligible executor for the ready path.
The routine's absolute expiry may independently win. Side effects inside a
started script are not exactly-once across process death.

| Config | Direct TLC result | Shortest trace (including initial state) |
|---|---|---|
| ScreenDoubleResume | ScreenResumesOnce violated, rc=12 | 11 states: AskScreen, BindScreen, ClaimViewer, ReadScreen twice, CompleteScreen, ResumeClaim, ResumeTick, stale duplicate CompleteScreen, ResumeClaim again. |
| ScreenStaleDone | OnlyCurrentScreenCompletes violated, rc=12 | 12 states: AskScreen, BindScreen, ClaimViewer, ReadScreen twice, CompleteScreen, ResumeClaim, ResumeTick, AskScreen for generation 2, BindScreen, late CompleteScreen from generation 1. |
| ScreenLostLink | ScreenWaitEnds violated, rc=13 | AskScreen, BindScreen, Restart, ExpireLink, then stuttering forever at the linked wait. |
| ScreenFixed | No invariant or temporal violation, rc=0 | 6,135 generated; 1,250 distinct states, queue empty. |

The direct runs used TLC 1.7.4, one worker, fingerprint seed 0; the runner's
expected-violation comparison separately checks the older configurations.
The three fault policies are intentionally incorrect models, not observed
production failures from this implementation. The simplified diagram hides
the worker read and rejection self-steps; the table retains them.

### Screen transitions mapped to the implementation

Paths below use R = `src/services/routines`, H =
`src/server/routes/desktop_handoff`, S = `src/server`. The coordinates
refer to this branch's implementation (based on `57a43935a5`). Use the
pushed commit for all paths, not a later main checkout.

| Transition | Implementation anchor |
|---|---|
| AskScreen | R/action.rs:95, R/runtime.rs:538 → R/store/screen_wait.rs:62 (lease/owner/generation check, run and routine paused together) |
| BindScreen | H/mod.rs:151 (creator), :253 (driver already prepared), R/store/screen_wait.rs:223,253 (durable bind), H/store.rs:37 (publish) |
| ClaimViewer | H/mod.rs:99,302 (peer and first viewer cookie) |
| CompleteScreen | H/mod.rs:455,467 → R/store/screen_wait.rs:231,253,262 (linked → ready and transaction notification) |
| RejectDuplicate | H/store.rs:50,57, H/mod.rs:455 (serialized done), R/store/screen_wait.rs:253 (state CAS) |
| RejectOldGeneration | R/store/screen_wait.rs:253 (run/generation/ref, pinned agent and owner), H/mod.rs:467 |
| ExpireLink | H/store.rs:37,50,65 (monotonic DB-derived deadline; lose the link, not the wait) |
| ExpireScreen | S/routine_runtime.rs:63 → R/store/screen_wait.rs:174,189 (due check after locks, terminal skipped and owner release in one transaction) |
| Restart | H/mod.rs:41,45 (new sessions); S/routine_runtime.rs:63,75 (durable upkeep) |
| RecoverWaiting | S/routine_runtime.rs:391 (DB deadline) → R/store/screen_wait.rs:174,189 (no automatic new link) |
| RecoverReady | S/routine_runtime.rs:334,257 → R/store/scheduled_claim.rs:34 (lost notify or restart) |
| ReRequest | H/mod.rs:151 (waiting but unbound); S/routes/routines/handlers.rs:553 → R/store.rs:333 (new explicit run after expiry) |
| ResumeClaim | R/store/scheduled_claim.rs:34,117 → R/store/screen_wait.rs:121,150 (same ID, new lease and preserved checkpoint) |
| ResumeTick | R/runtime/claimed.rs:57,95 (completion trigger and script checkpoint) |
| FinishScreenRun | R/runtime/claimed.rs:214 → R/runtime.rs:458 → R/store/recovery.rs:19 |
| RecoverInterrupted | S/routine_runtime.rs:75 → R/store.rs:738 (claimed lease; original slot already consumed) |

| Entry point | Route / behavior for a screen wait |
|---|---|
| Scheduled | R/store/scheduled_claim.rs:27,125 seeds the ordinary due; an active owner cannot acquire a second run. |
| Common due / execution loop | S/routine_runtime.rs:205,257 → R/store/scheduled_claim.rs:34; remains in the same batch and placement budget. |
| Run-now | S/routes/routines/handlers.rs:553,605 → R/store.rs:333,341; cannot replace the owner. |
| Hook | S/routes/routines/hook.rs:32 → R/store/hook.rs:44; first execution can pause; no hook replay after done. |
| Batch delivery | S/routes/routines/handlers.rs:461 (forwarding); R/runtime.rs:69 (execute due runs); neither creates an alternate resume path. |
| Wake check | R/runtime/claimed.rs:35,57 → R/check_window.rs:28; completed human gate has its own trigger, no repeated check. |
| Operator pause/resume | S/routes/routines/handlers.rs:380,395 → R/store/pause_resume.rs:23,52; no override of a screen-owned pause. |
| Definition / detach | R/store/definition_writes.rs:121 and R/store/retirement.rs:6; active wait cannot be altered or detached. |
| Decision | R/store/decision_wait.rs:45,106; separate registration and settlement. |
| Failure recovery | S/worker_registry/registry.rs:336 → S/routine_runtime.rs:43,63,75; lost wait expires; ready is reclaimed; a lost running lease is interrupted. |

Manual resume cannot bypass a screen-owned pause. The screen tuple persists
until completion, expiry or same-run claim by the current owner. On the
ordinary help route `done` still delivers input; the routine completion branch
does not call that delivery route.

The targeted two-model runner matched every expected result: 26/26 configs,
0 incomplete, 53.9 seconds, final `STEP_RC=0`.

<!-- doc-path-refs: removed H/mod.rs H/store.rs R/action.rs R/check_window.rs R/runtime.rs R/runtime/claimed.rs R/store.rs R/store/decision_wait.rs R/store/definition_writes.rs R/store/hook.rs R/store/pause_resume.rs R/store/recovery.rs R/store/retirement.rs R/store/scheduled_claim.rs R/store/screen_wait.rs S/routes/routines/handlers.rs S/routes/routines/hook.rs S/routine_runtime.rs S/worker_registry/registry.rs -->
