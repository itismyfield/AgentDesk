---------------------------- MODULE RoutineTurn ----------------------------
EXTENDS Naturals
VARIABLES phase, receipt, inputs, retries, finalCards, hasCard
vars == <<phase, receipt, inputs, retries, finalCards, hasCard>>

Init == /\ phase = "ready"
        /\ receipt = "none"
        /\ inputs = 0
        /\ retries = 0
        /\ finalCards = 0
        /\ hasCard \in BOOLEAN

Accept == /\ phase = "ready"
          /\ phase' = "pending"
          /\ inputs' = inputs + 1
          /\ UNCHANGED <<receipt, retries, finalCards, hasCard>>

Observe == /\ phase = "pending"
           /\ receipt = "none"
           /\ receipt' \in {"normal", "generation_failure"}
           /\ UNCHANGED <<phase, inputs, retries, finalCards, hasCard>>

Project == /\ phase = "pending"
           /\ receipt # "none"
           /\ phase' = IF receipt = "generation_failure" THEN "failed" ELSE "normal"
           /\ UNCHANGED <<receipt, inputs, retries, finalCards, hasCard>>

Render == /\ phase = "failed"
          /\ hasCard /\ finalCards = 0
          /\ finalCards' = 1
          /\ UNCHANGED <<phase, receipt, inputs, retries, hasCard>>

RecoverOrDuplicate == UNCHANGED vars

Next == Accept \/ Observe \/ Project \/ Render \/ RecoverOrDuplicate

Spec == Init /\ [][Next]_vars /\ WF_vars(Project) /\ WF_vars(Render)

Safe == /\ inputs <= 1
        /\ retries = 0
        /\ finalCards <= 1
        /\ (receipt = "generation_failure" => phase \notin {"ready", "normal"})
        /\ (phase = "failed" => receipt = "generation_failure")
        /\ (finalCards = 1 => hasCard /\ phase = "failed")

Progress == /\ ((receipt = "generation_failure") ~> (phase = "failed"))
            /\ ((phase = "failed" /\ hasCard) ~> (finalCards = 1))
=============================================================================
