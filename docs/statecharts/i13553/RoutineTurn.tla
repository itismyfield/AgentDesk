---------------------------- MODULE RoutineTurn ----------------------------
EXTENDS Naturals
VARIABLES phase, receipt, inputs, retries, toolsDuringRetry, finalCards, hasCard
vars == <<phase, receipt, inputs, retries, toolsDuringRetry, finalCards, hasCard>>

Init == /\ phase = "ready"
        /\ receipt = "none"
        /\ inputs = 0
        /\ retries = 0
        /\ toolsDuringRetry = 0
        /\ finalCards = 0
        /\ hasCard \in BOOLEAN

Accept == /\ phase = "ready"
          /\ phase' = "pending"
          /\ inputs' = inputs + 1
          /\ UNCHANGED <<receipt, retries, toolsDuringRetry, finalCards, hasCard>>

CompleteFirst == /\ phase = "pending"
                 /\ receipt = "none"
                 /\ retries = 0
                 /\ receipt' = "normal"
                 /\ UNCHANGED <<phase, inputs, retries, toolsDuringRetry, finalCards, hasCard>>

StartAnswerRetry == /\ phase = "pending"
                    /\ receipt = "none"
                    /\ retries = 0
                    /\ phase' = "retrying"
                    /\ retries' = 1
                    /\ UNCHANGED <<receipt, inputs, toolsDuringRetry, finalCards, hasCard>>

FinishAnswerRetry == /\ phase = "retrying"
                     /\ receipt = "none"
                     /\ retries = 1
                     /\ receipt' \in {"normal", "generation_failure"}
                     /\ phase' = "pending"
                     /\ UNCHANGED <<inputs, retries, toolsDuringRetry, finalCards, hasCard>>

FailWithoutRetry == /\ phase = "pending"
                    /\ receipt = "none"
                    /\ retries = 0
                    /\ receipt' = "non_retryable_failure"
                    /\ UNCHANGED <<phase, inputs, retries, toolsDuringRetry, finalCards, hasCard>>

Project == /\ phase = "pending"
           /\ receipt # "none"
           /\ phase' = IF receipt = "normal" THEN "normal" ELSE "failed"
           /\ UNCHANGED <<receipt, inputs, retries, toolsDuringRetry, finalCards, hasCard>>

Render == /\ phase = "failed"
          /\ hasCard /\ finalCards = 0
          /\ finalCards' = 1
          /\ UNCHANGED <<phase, receipt, inputs, retries, toolsDuringRetry, hasCard>>

RecoverOrDuplicate == UNCHANGED vars

Next == Accept \/ CompleteFirst \/ StartAnswerRetry \/ FinishAnswerRetry
        \/ FailWithoutRetry \/ Project \/ Render \/ RecoverOrDuplicate

Spec == Init /\ [][Next]_vars /\ WF_vars(FinishAnswerRetry) /\ WF_vars(Project) /\ WF_vars(Render)

Safe == /\ inputs <= 1
        /\ retries <= 1
        /\ toolsDuringRetry = 0
        /\ finalCards <= 1
        /\ (receipt \in {"generation_failure", "non_retryable_failure"} => phase \notin {"ready", "normal"})
        /\ (phase = "failed" => receipt \in {"generation_failure", "non_retryable_failure"})
        /\ (phase = "retrying" => retries = 1 /\ receipt = "none")
        /\ (receipt = "generation_failure" => retries = 1)
        /\ (finalCards = 1 => hasCard /\ phase = "failed")

Progress == /\ ((phase = "retrying") ~> (receipt # "none"))
            /\ ((receipt \in {"generation_failure", "non_retryable_failure"}) ~> (phase = "failed"))
            /\ ((phase = "failed" /\ hasCard) ~> (finalCards = 1))
=============================================================================
