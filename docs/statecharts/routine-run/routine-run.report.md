# Routine run: one ordinary intake

#8595, #8738 and #8372 retire the routine-owned execution engine. A claimed
run can finish without agent input, or it can record one Announce outbox input
and finish. A channel run targets the primary channel. A thread run, including
an unspecified mode, targets a fresh public thread; setup failure never falls
back to the primary channel. Terminal success for an agent action means
**input enqueued**, not Discord accepted it or a provider completed a turn.

The routine claim, outbox row, checkpoint and quiet marker are represented at
their transaction boundary. A rollback or interruption leaves no outbox
input. When a check requires one fire per window, the saved check window end
suppresses another check in that window. The model uses two possible runs and
two open KST slots with closed slots around them. A claim may span clock slots.
Only the selected node may take a due claim. The model alternates the
selected node across runs without introducing a node lease or another claim.
In production, the local worker filters eligible IDs, locks the matching
due rows and rechecks placement before insertion (`src/services/routines/store/scheduled_claim.rs:73–104`); the model abstracts placement evidence.

For a one-shot wake-watch, an unsatisfied check leaves no input and does not
consume the registration. A due registration can expire even if its selected
node is unavailable. Before starting the check, the executor checks expiry;
when enqueueing it reads the database clock after locking the run and again
after staging the outbox row under a savepoint. At or after the deadline the
staged row rolls back. A successfully accepted input and the completed,
paused registration commit together. A later send can cross the deadline;
it is not another input admission. Losing the transaction before that commit
leaves neither a finished wake nor a visible input. See
`src/services/routines/runtime/claimed.rs:14–37` and
`src/services/routines/store/recovery.rs:93–131,223–245`.

| Config | Expected result |
|---|---|
| Channel, Thread, Script, CheckWindow | No rule violation. A claimed run eventually reaches a terminal state under weak fairness of run progress. |
| WakeWatch | One placement-local claim at a time. No outbox after expiry, no rearm after a committed one-shot, and a send requires committed acceptance. |
| SplitEnqueue | A pre-commit outbox write breaks atomic completion and can enqueue twice. |
| Resend | A completed run can write another outbox input. |
| DropCheckpoint | A committed detection is not saved and can fire again in the next window. |
| DropQuiet | A second check can occur within the quiet window and emit a second input. |
| PrimaryFallback, SharedThread | A thread run targets the primary channel or an earlier run's thread. |
| ScriptAgent | A script-only run writes an agent input. |

The model does not promise exactly one Discord network post, a successful
Discord thread creation, a provider answer, or a verified binding. A thread
can be created independently of the transaction that enqueues its input.
Ordinary intake owns parent-channel routing, admission and turn execution.
A proven idle Claude or Codex Herdr execution on a routine thread uses the
existing fenced cleanup; the model does not check host termination or cold
resume. Those are separate integration checks.
