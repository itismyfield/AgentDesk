---- MODULE Onboarding ----
EXTENDS Naturals
VARIABLES stage, saved, checked, received, writes
vars == <<stage, saved, checked, received, writes>>
Init == /\ stage = "None"
        /\ saved = FALSE /\ checked = FALSE /\ received = FALSE
        /\ writes = 0
Begin == /\ stage \in {"None","Waiting","Saved","Observed"}
         /\ stage' = "Checking"
         /\ checked' = FALSE /\ received' = FALSE
         /\ UNCHANGED <<saved,writes>>
Wait == /\ stage = "Checking"
        /\ stage' = "Waiting"
        /\ checked' = FALSE
        /\ UNCHANGED <<saved,received,writes>>
Verify == /\ stage = "Checking" /\ ~checked
          /\ checked' = TRUE
          /\ UNCHANGED <<stage,saved,received,writes>>
Save == /\ stage = "Checking" /\ checked
        /\ stage' = "Saved" /\ saved' = TRUE
        /\ writes' = IF saved THEN writes ELSE writes + 1
        /\ UNCHANGED <<checked,received>>
ReadReply == /\ stage = "Saved" /\ checked
             /\ stage' = "Observed" /\ received' = TRUE
             /\ UNCHANGED <<saved,checked,writes>>
Edit == /\ stage # "None"
        /\ stage' = "Checking"
        /\ saved' = FALSE /\ received' = FALSE /\ checked' = FALSE
        /\ writes' = 0
Interrupt == /\ stage # "None"
             /\ stage' = "None"
             /\ received' = FALSE /\ checked' = FALSE
             /\ UNCHANGED <<saved,writes>>
Next == Begin \/ Wait \/ Verify \/ Save \/ ReadReply \/ Edit \/ Interrupt
OncePerPlan == writes <= 1
CurrentChecks == stage \in {"Saved","Observed"} => (checked /\ saved)
RealReply == (stage = "Observed") <=> received
====
