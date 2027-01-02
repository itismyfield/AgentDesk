---------------------------- MODULE RoutineTurn ----------------------------
EXTENDS Naturals
VARIABLES phase, receipt, inputs, retries, toolObservedDuringRetry, finalCards, hasCard
vars == <<phase, receipt, inputs, retries, toolObservedDuringRetry, finalCards, hasCard>>

Init == /\ phase = "ready"
        /\ receipt = "none"
        /\ inputs = 0
        /\ retries = 0
        /\ toolObservedDuringRetry = FALSE
        /\ finalCards = 0
        /\ hasCard \in BOOLEAN

Accept == /\ phase = "ready"
          /\ phase' = "pending"
          /\ inputs' = inputs + 1
          /\ UNCHANGED <<receipt, retries, toolObservedDuringRetry, finalCards, hasCard>>

CompleteFirst == /\ phase = "pending"
                 /\ receipt = "none"
                 /\ retries = 0
                 /\ receipt' = "normal"
                 /\ UNCHANGED <<phase, inputs, retries, toolObservedDuringRetry, finalCards, hasCard>>

StartAnswerRetry == /\ phase = "pending"
                    /\ receipt = "none"
                    /\ retries = 0
                    /\ phase' = "retrying"
                    /\ retries' = 1
                    /\ UNCHANGED <<receipt, inputs, toolObservedDuringRetry, finalCards, hasCard>>

FinishAnswerRetry == /\ phase = "retrying"
                     /\ receipt = "none"
                     /\ retries = 1
                     /\ receipt' \in {"normal", "generation_failure"}
                     /\ phase' = "pending"
                     /\ UNCHANGED <<inputs, retries, toolObservedDuringRetry, finalCards, hasCard>>

AbortRetryOnTool == /\ phase = "retrying"
                    /\ receipt = "none"
                    /\ retries = 1
                    /\ toolObservedDuringRetry' = TRUE
                    /\ receipt' = "tool_aborted_failure"
                    /\ phase' = "pending"
                    /\ UNCHANGED <<inputs, retries, finalCards, hasCard>>

FailWithoutRetry == /\ phase = "pending"
                    /\ receipt = "none"
                    /\ retries = 0
                    /\ receipt' = "non_retryable_failure"
                    /\ UNCHANGED <<phase, inputs, retries, toolObservedDuringRetry, finalCards, hasCard>>

Project == /\ phase = "pending"
           /\ receipt # "none"
           /\ phase' = IF receipt = "normal" THEN "normal" ELSE "failed"
           /\ UNCHANGED <<receipt, inputs, retries, toolObservedDuringRetry, finalCards, hasCard>>

Render == /\ phase = "failed"
          /\ hasCard /\ finalCards = 0
          /\ finalCards' = 1
          /\ UNCHANGED <<phase, receipt, inputs, retries, toolObservedDuringRetry, hasCard>>

RecoverOrDuplicate == UNCHANGED vars

Next == Accept \/ CompleteFirst \/ StartAnswerRetry \/ FinishAnswerRetry
        \/ AbortRetryOnTool \/ FailWithoutRetry \/ Project \/ Render \/ RecoverOrDuplicate

Spec == Init /\ [][Next]_vars
        /\ WF_vars(FinishAnswerRetry \/ AbortRetryOnTool)
        /\ WF_vars(Project)
        /\ WF_vars(Render)

Safe == /\ inputs <= 1
        /\ retries <= 1
        /\ finalCards <= 1
        /\ (receipt \in {"generation_failure", "tool_aborted_failure", "non_retryable_failure"}
            => phase \notin {"ready", "normal"})
        /\ (phase = "failed"
            => receipt \in {"generation_failure", "tool_aborted_failure", "non_retryable_failure"})
        /\ (phase = "retrying" => retries = 1 /\ receipt = "none")
        /\ (receipt \in {"generation_failure", "tool_aborted_failure"} => retries = 1)
        /\ (toolObservedDuringRetry
            => receipt = "tool_aborted_failure" /\ phase \notin {"ready", "normal"})
        /\ (finalCards = 1 => hasCard /\ phase = "failed")

Progress == /\ ((phase = "retrying") ~> (receipt # "none"))
            /\ ((receipt \in {"generation_failure", "tool_aborted_failure", "non_retryable_failure"})
                ~> (phase = "failed"))
            /\ ((phase = "failed" /\ hasCard) ~> (finalCards = 1))
=============================================================================
