------------------------- MODULE RemoteMailbox -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
VARIABLES phase, sends, owner, progress, finals, notices

VARIABLES partCount, confirmedPrefix, inFlightPart, publicationEnabled, quotaReserved, destination
request == <<phase, sends, owner, progress, finals, notices>>
delivery == <<partCount, confirmedPrefix, inFlightPart, publicationEnabled, quotaReserved, destination>>
vars == <<request, delivery>>
Open == phase \in {"registered", "sending", "accepted", "progress"}
Init == /\ phase = "registered"
        /\ sends = 0
        /\ owner = "none"
        /\ progress = {}
        /\ finals = 0
        /\ notices = 0
        /\ publicationEnabled \in BOOLEAN
        /\ partCount = 0
        /\ quotaReserved = 0
        /\ confirmedPrefix = {}
        /\ inFlightPart = 0
        /\ destination = "none"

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
RequestStep == Claim \/ Accepted \/ Rejected \/ Resolve \/ Progress \/ Final \/ Duplicate \/ Retry

Reserve == /\ publicationEnabled
           /\ partCount = 0 \/ (Fault = "double" /\ quotaReserved = 3)
           /\ partCount' = 3
           /\ quotaReserved' = quotaReserved + 3
           /\ destination' = "dot"
           /\ UNCHANGED <<publicationEnabled, confirmedPrefix, inFlightPart>>

QueueAnswer == /\ phase = "final" /\ partCount = 0
               /\ partCount' = 3
               /\ destination' = "original"
               /\ UNCHANGED <<publicationEnabled, confirmedPrefix, inFlightPart, quotaReserved>>

BeginPart == /\ inFlightPart = 0
             /\ Cardinality(confirmedPrefix) < partCount
             /\ inFlightPart' = Cardinality(confirmedPrefix) + 1
             /\ destination' = IF Fault = "redirect" THEN "other" ELSE destination
             /\ UNCHANGED <<partCount, confirmedPrefix, publicationEnabled, quotaReserved>>

Receipt == /\ inFlightPart > 0
           /\ confirmedPrefix' = confirmedPrefix \cup
                 {IF Fault = "skip" THEN inFlightPart + 1 ELSE inFlightPart}
           /\ inFlightPart' = 0
           /\ UNCHANGED <<partCount, publicationEnabled, quotaReserved, destination>>

Overtake == /\ Fault = "early" /\ inFlightPart > 0 /\ inFlightPart < partCount
            /\ inFlightPart' = inFlightPart + 1
            /\ UNCHANGED <<partCount, confirmedPrefix, publicationEnabled, quotaReserved, destination>>

Next == \/ (RequestStep /\ UNCHANGED delivery)
        \/ ((Reserve \/ QueueAnswer \/ BeginPart \/ Receipt \/ Overtake) /\ UNCHANGED request)
Spec == Init /\ [][Next]_vars /\ WF_vars(Resolve /\ UNCHANGED delivery)

HomeOnly == sends > 0 => owner = "home"
NoResend == sends <= 1
AtomicNotice == (phase \in {"registration_failed","timed_out","delivery_unknown"}) <=> (notices = 1)
OneAnswer == finals <= 1 /\ (phase = "final" <=> finals > 0)
BoundedProgress == Cardinality(progress) <= 2
Prefix == confirmedPrefix = 1..Cardinality(confirmedPrefix) /\ Cardinality(confirmedPrefix) <= partCount
InOrder == inFlightPart = 0 \/ inFlightPart = Cardinality(confirmedPrefix) + 1
Quota == quotaReserved <= 12 /\ (quotaReserved = 0 \/ (publicationEnabled /\ quotaReserved = partCount))
BoundDestination == destination = IF partCount = 0 THEN "none" ELSE IF quotaReserved > 0 THEN "dot" ELSE "original"
EventuallySettled == <>[](~Open)
=============================================================================
