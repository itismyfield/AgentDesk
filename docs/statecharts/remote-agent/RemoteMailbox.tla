------------------------- MODULE RemoteMailbox -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
VARIABLES phase, sends, owner, progress, finals, notices

vars == <<phase, sends, owner, progress, finals, notices>>
Open == phase \in {"registered", "sending", "accepted", "progress"}
Init == /\ phase = "registered"
        /\ sends = 0
        /\ owner = "none"
        /\ progress = {}
        /\ finals = 0
        /\ notices = 0

Claim == /\ phase = "registered"
         /\ phase' = "sending"
         /\ sends' = sends + 1
         /\ owner' \in IF Fault = "foreign" THEN {"home", "away"} ELSE {"home"}
         /\ UNCHANGED <<progress, finals, notices>>

Accepted == /\ phase = "sending"
            /\ phase' = "accepted"
            /\ UNCHANGED <<sends, owner, progress, finals, notices>>

Rejected == /\ phase = "sending"
            /\ phase' = "registration_failed"
            /\ notices' = 1
            /\ UNCHANGED <<sends, owner, progress, finals>>

Unknown == /\ phase = "sending"
           /\ phase' = "delivery_unknown"
           /\ notices' = IF Fault = "split" THEN 0 ELSE 1
           /\ UNCHANGED <<sends, owner, progress, finals>>

Retry == /\ phase = "delivery_unknown"
         /\ Fault = "retry"
         /\ sends < 2
         /\ sends' = sends + 1
         /\ UNCHANGED <<phase, owner, progress, finals, notices>>

Replyable == phase \in {"sending", "accepted", "progress"}
Progress == /\ Replyable
            /\ phase' = "progress"
            /\ \E item \in {1,2} : progress' = progress \cup {item}
            /\ UNCHANGED <<sends, owner, finals, notices>>

Final == /\ Replyable
         /\ phase' = "final"
         /\ finals' = 1
         /\ UNCHANGED <<sends, owner, progress, notices>>

Duplicate == /\ phase = "final" /\ finals < 2
             /\ finals' = IF Fault = "duplicate" THEN finals + 1 ELSE finals
             /\ UNCHANGED <<phase, owner, sends, progress, notices>>

Timeout == /\ Open /\ phase # "sending"
           /\ phase' = "timed_out"
           /\ notices' = 1
           /\ UNCHANGED <<sends, owner, progress, finals>>

Resolve == Timeout \/ Unknown
Next == Claim \/ Accepted \/ Rejected \/ Resolve \/ Progress \/ Final \/ Duplicate \/ Retry
Spec == Init /\ [][Next]_vars /\ WF_vars(Resolve)

HomeOnly == sends > 0 => owner = "home"
NoResend == sends <= 1
AtomicNotice == (phase \in {"registration_failed","timed_out","delivery_unknown"}) <=> (notices = 1)
OneAnswer == finals <= 1 /\ (phase = "final" <=> finals > 0)
BoundedProgress == Cardinality(progress) <= 2
EventuallySettled == <>[](~Open)
=============================================================================
