---- MODULE MidPostRestartNoPriorBot ----
EXTENDS Naturals
VARIABLES phase, first, follow, proof, recent, visible
vars == <<phase, first, follow, proof, recent, visible>>

Init == /\ phase = "prepared"
        /\ first \in 0..1
        /\ follow = 0
        /\ proof = FALSE
        /\ recent \in BOOLEAN
        /\ visible \in BOOLEAN

Scan == /\ phase = "prepared"
        /\ phase' = IF visible /\ first = 1 THEN "posted"
                     ELSE IF recent THEN "nonce" ELSE "handoff"
        /\ UNCHANGED <<first, follow, proof, recent, visible>>

Resume == /\ phase = "nonce"
          /\ first' = IF first = 1 THEN first ELSE first + 1
          /\ phase' \in {"posted", "handoff"}
          /\ UNCHANGED <<follow, proof, recent, visible>>

NextReply == /\ phase \in {"posted", "handoff"}
             /\ follow = 0
             /\ follow' = follow + 1
             /\ UNCHANGED <<phase, first, proof, recent, visible>>

Refresh == /\ phase = "handoff" /\ follow = 1 /\ ~proof
           /\ proof' = TRUE
           /\ UNCHANGED <<phase, first, follow, recent, visible>>

Probe == /\ phase = "handoff" /\ proof
         /\ first' = IF first = 0 THEN first + 1 ELSE first
         /\ phase' = "posted"
         /\ UNCHANGED <<follow, proof, recent, visible>>

Step == Scan \/ Resume \/ NextReply \/ Refresh \/ Probe
Spec == Init /\ [][Step]_vars /\ WF_vars(Step)
NoDuplicates == first <= 1 /\ follow <= 1
NonBlocking == phase = "handoff" /\ follow = 0 => ENABLED NextReply
Delivered == <>(first = 1 /\ follow = 1 /\ phase = "posted")
====
