---- MODULE HerdrHandoffNonce ----
EXTENDS Naturals, TLC
CONSTANTS Mutant, Start, Transcript, IdPolicy, Again,
          Verified, PinPolicy
VARIABLES herdrPane, marker, recorded, msg, captured, rebooted, taken,
          rowState, rowNonce, rounds, verified, deaths, succ, seen, told, fresh
dead == <<deaths, succ, seen, told, fresh>>
vars == <<herdrPane, marker, recorded, msg, captured, rebooted, taken,
          rowState, rowNonce, rounds, verified, dead>>
Dies == Start = "deadresume"

Init == /\ herdrPane = IF Start \in {"herdrother", "herdrlive"} THEN "alive" ELSE "none"
        /\ marker = "h1" /\ recorded = "h1"
        /\ msg = "queued" /\ captured = FALSE /\ rebooted = FALSE
        /\ taken = "none"
        /\ rowState = IF Start = "herdrlive" THEN "live" ELSE "retired"
        /\ rowNonce = IF Start \in {"herdrretired", "herdrlive", "deadresume"} THEN "h1" ELSE "h0"
        /\ rounds = 1
        /\ verified = Verified
        /\ deaths = 0 /\ succ = FALSE /\ seen = FALSE /\ told = 0 /\ fresh = FALSE

Mismatch == marker # recorded
SuccessorRetired == rowState = "retired" /\ succ /\ Mutant \notin {"DeadBefore", "NoSuccessor"}
Spent == rowState = "retired" /\ succ /\ (seen \/ Mutant # "WaitCount")
Stale == Spent /\ deaths >= 1 /\ Mutant \notin {"DeadBefore", "NoFresh"}
Refused == Mismatch /\ ~SuccessorRetired
\* A Retired row is written only for the confirmed-ended execution of its owner and nonce.
HerdrRetired == /\ (rowState = "retired" \/ Mutant = "IdNoRetired")
                /\ (rowNonce = recorded \/ Mutant = "IdNoNonce")
EndProof == SuccessorRetired \/ (IdPolicy = "fixed" /\ HerdrRetired)
PinOk == \/ verified
         \/ /\ PinPolicy = "fixed"
            /\ (rowState = "retired" \/ Mutant = "RecNoRetired")
            /\ (rowNonce = recorded \/ Mutant = "RecNoNonce")
            /\ Transcript \in {"same", "renumbered"}
\* The transcript check after the nonce check: only the recorded file passes, under its new
\* device number once the execution that logged the binding is proven ended.
IdentityOk ==
    \/ Transcript = "same"
    \/ /\ IdPolicy = "fixed"
       /\ (Transcript = "renumbered" \/ (Mutant = "IdNoOwn" /\ Transcript = "foreign")
           \/ (Mutant = "IdNoInode" /\ Transcript = "rewritten"))
       /\ (EndProof \/ Mutant = "IdNoEnd")
OtherAlive == herdrPane = "alive"
Launch == /\ msg \in {"queued", "rejected"}
          /\ IF Stale THEN
                    /\ captured' = (captured \/ OtherAlive)
                    /\ marker' = "h2" /\ recorded' = "h2"
                    /\ msg' = "delivered"
                    /\ herdrPane' = "alive" /\ rowState' = "bound" /\ rowNonce' = "h2"
                    /\ fresh' = TRUE /\ told' = 1 /\ verified' = FALSE
                    /\ UNCHANGED <<taken, deaths, succ, seen>>
               ELSE IF ~PinOk \/ Refused \/ ~IdentityOk THEN
                    /\ msg' = "rejected"
                    /\ UNCHANGED <<herdrPane, marker, recorded, captured, taken,
                                   rowState, rowNonce, verified, dead>>
               ELSE IF Dies THEN
                    /\ captured' = (captured \/ OtherAlive) /\ taken' = Transcript
                    /\ marker' = "h2" /\ rowState' = "retired" /\ rowNonce' = "h2"
                    /\ msg' = "queued" /\ succ' = TRUE /\ seen' \in BOOLEAN
                    /\ deaths' = IF Spent THEN 1 ELSE 0
                    /\ UNCHANGED <<herdrPane, recorded, verified, told, fresh>>
               ELSE
                    /\ captured' = (captured \/ OtherAlive) /\ taken' = Transcript
                    /\ marker' = "h2" /\ recorded' = "h2"
                    /\ msg' = "delivered"
                    /\ herdrPane' = "alive" /\ rowState' = "bound" /\ rowNonce' = "h2"
                    \* The new execution's own resume start is a stat of the same file.
                    /\ verified' = FALSE
                    /\ UNCHANGED <<dead>>
          /\ UNCHANGED <<rebooted, rounds>>
\* A rejected input is resent by the user and judged again from the same markers.
Resend == /\ msg = "rejected" /\ msg' = "queued"
          /\ UNCHANGED <<herdrPane, marker, recorded, captured, rebooted, taken, rowState, rowNonce, rounds, verified, dead>>
\* Restart without file cleanup: markers and the binding log stay; only memory is rebuilt.
\* Boot orphan sweep and partial marker writes are not modeled.
\* The transcript, its first record and the binding record are files, so a restart judges them alike.
Boot == /\ ~rebooted /\ rebooted' = TRUE
        /\ UNCHANGED <<herdrPane, marker, recorded, msg, captured, taken, rowState, rowNonce, rounds, verified, dead>>
\* A restart's reconnect logs a verified source only for a live listed execution, whose Bound row
\* takes the bound path and never this judgment, so it is not modeled.

\* Another host reboot: h2 ends, recovery retires its row and the volume is renumbered again.
Reboot == /\ Again /\ msg = "delivered" /\ rounds = 1
          /\ herdrPane' = "none" /\ rowState' = "retired" /\ msg' = "queued" /\ rounds' = 2
          /\ UNCHANGED <<marker, recorded, captured, rebooted, taken, rowNonce, verified, dead>>

Next == Launch \/ Resend \/ Boot \/ Reboot
Spec == Init /\ [][Next]_vars /\ WF_vars(Launch)
        /\ WF_vars(Reboot)
TypeOK == /\ herdrPane \in {"none", "alive"}
          /\ marker \in {"h1", "h2"} /\ recorded \in {"h1", "h2"}
          /\ msg \in {"queued", "rejected", "delivered"}
          /\ taken \in {"none", "same", "renumbered", "rewritten", "foreign"}
          /\ rowState \in {"none", "legacy", "retired", "bound", "live"} /\ rowNonce \in {"h0", "h1", "h2"}
          /\ rounds \in 1..2 /\ verified \in BOOLEAN
          /\ deaths \in 0..1 /\ succ \in BOOLEAN /\ seen \in BOOLEAN /\ told \in 0..1 /\ fresh \in BOOLEAN
\* Safety: no launch takes the binding while another execution still runs.
NoCapture == ~captured
\* Safety: a launch resumes only the recorded transcript file, never another session's or inode.
OwnTranscript == taken \in {"none", "same", "renumbered"}
\* Liveness: the first message after the switch reaches the new herdr session.
Delivered == <> (msg = "delivered")
\* Liveness: a resume whose provider keeps exiting ends in a started turn, fresh only once told.
ResumeOrFresh == <> (msg = "delivered" /\ (fresh => told = 1))
\* Liveness: after the second reboot the next message reaches a new herdr session as well.
DeliveredAgain == <> (rounds = 2 /\ msg = "delivered")
====
