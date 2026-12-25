---- MODULE MidPostRestartNoPriorBot ----
EXTENDS Naturals
CONSTANT LegacySettlement
VARIABLES waitSeconds, phase, first, follow, proof, recent, visible
vars == <<waitSeconds, phase, first, follow, proof, recent, visible>>

Init == /\ waitSeconds = 0
        /\ phase = "prepared"
        /\ first \in 0..1
        /\ follow = 0
        /\ proof = FALSE
        /\ recent \in BOOLEAN
        /\ visible \in BOOLEAN

Scan == /\ phase = "prepared"
        /\ waitSeconds' = IF LegacySettlement THEN 10 ELSE 0
        /\ phase' = IF visible /\ first = 1 THEN "posted"
                     ELSE IF LegacySettlement THEN "recheck"
                     ELSE IF recent THEN "nonce" ELSE "handoff"
        /\ UNCHANGED <<first, follow, proof, recent, visible>>

Recheck == /\ phase = "recheck"
           /\ waitSeconds' = waitSeconds + 20
           /\ phase' = "handoff"
           /\ UNCHANGED <<first, follow, proof, recent, visible>>

Resume == /\ phase = "nonce"
          /\ first' = IF first = 1 THEN first ELSE first + 1
          /\ phase' \in {"posted", "handoff"}
          /\ UNCHANGED <<waitSeconds, follow, proof, recent, visible>>

NextReply == /\ phase \in {"posted", "handoff"}
             /\ follow = 0
             /\ follow' = follow + 1
             /\ UNCHANGED <<waitSeconds, phase, first, proof, recent, visible>>

Refresh == /\ ~LegacySettlement
           /\ phase = "handoff" /\ follow = 1 /\ ~proof
           /\ proof' = TRUE
           /\ UNCHANGED <<waitSeconds, phase, first, follow, recent, visible>>

Probe == /\ phase = "handoff" /\ proof
         /\ first' = IF first = 0 THEN first + 1 ELSE first
         /\ phase' = "posted"
         /\ UNCHANGED <<waitSeconds, follow, proof, recent, visible>>

Step == Scan \/ Recheck \/ Resume \/ NextReply \/ Refresh \/ Probe
Spec == Init /\ [][Step]_vars /\ WF_vars(Step)
NoDuplicates == first <= 1 /\ follow <= 1
NonBlocking == follow = 0 => waitSeconds < 10
Delivered == <>(first = 1 /\ follow = 1 /\ phase = "posted")
====
