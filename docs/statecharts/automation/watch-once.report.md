# WatchOnce

```mermaid
stateDiagram-v2
    [*] --> Waiting: W1
    Waiting --> Checking: W2
    Checking --> Waiting: W3 miss or failure
    Checking --> Admitting: W4
    Admitting --> Accepted: input committed
    Accepted --> Completed: W5
    Accepted --> Recovering: W6 interrupted
    Admitting --> Recovering: W6 interrupted
    Recovering --> Completed: W7 receipt
    Recovering --> Waiting: W8 absent
    Recovering --> Unconfirmed: W9 unavailable
    Unconfirmed --> Recovering: W10
    Admitting --> Waiting: W11 refused
    Checking --> Stopped: W12
    Admitting --> Stopped: W13
    Waiting --> Expired: W14
```

| Transition | Implementation |
| --- | --- |
| W1 | `src/server/routes/routines/handlers.rs` attach_routine and `store/definition_writes.rs` attach_routine_with_choice |
| W2 | `src/services/routines/store/scheduled_claim.rs` claim_placed_due_runs |
| W3–W4 | `runtime/claimed.rs` execute_claimed_script_run, `trigger.rs` wake_action, `builtin_check.rs` evaluate |
| W5 | `channel_input.rs` deliver, `store/once.rs` input_origin, `store/recovery.rs` close_run_guarded |
| W6 | `store.rs` recover_stale_running_runs |
| W7–W10 | `store/once.rs` interrupted_input, `runtime/claimed.rs` recover_once, `discord_port.rs` previous_input and `src/services/agents/input_result.rs` lookup |
| W11 | `runtime/claimed.rs` reject_input, `store/once.rs` skip_input |
| W12–W13 | `store/stop.rs` stop_routine and admission_settled, `store/pause_resume.rs` pause_routine, `store.rs` extend_run_lease and input_admission_live, `runtime.rs` close_action, `src/services/discord/health/routine_delivery.rs` start_routine_turn |
| W14 | `store/recovery.rs` expire_inactive_routines and close_run_guarded |

Paths without a prefix are relative to `src/services/routines/`. Waiting includes the interval until a retry. Stopped represents a confirmed pause until explicit resume, or the terminal detach written by `POST /api/automations/control`. The final admission check and acceptance are atomic in this model. The code holds the advisory lock of the input origin across both, and a stop, repeated ones included, waits for that lock after it commits. The model excludes global controls, requester isolation and cancellation of previously admitted turns.

TLC checked only the two automation configurations in `i8540-s3-watch-builtin-red` with STEP_RC=0. WatchOnce.cfg passed OncePerCondition, StopBeatsLateInput and CompletedHasReceipt. WatchOnceRunId.cfg lost the receipt across restart and broke OncePerCondition as expected. The counter saturates at two. A miss can return to Waiting before acceptance, interruption and recovery. A found receipt terminates the watch without a second admission.
