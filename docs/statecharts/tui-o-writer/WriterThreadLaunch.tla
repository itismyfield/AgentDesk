------------------------- MODULE WriterThreadLaunch -------------------------
EXTENDS Naturals
CONSTANTS Fix, Mut
VARIABLES registered, verified, writer, turn, body, next
vars == <<registered, verified, writer, turn, body, next>>

Early == Fix = "after" /\ Mut # "noEarly"
Init == /\ registered = Early          \* the launch registers before its first input
        /\ verified = FALSE /\ writer = "reserved" /\ turn = "running"
        /\ body = "unposted" /\ next = "queued"

\* A rehydrate pass: in the incident it ran and still left the writer without a source,
\* so nothing makes it happen in time (no fairness).
RehydratePass == /\ ~registered /\ registered' = TRUE
                 /\ UNCHANGED <<verified, writer, turn, body, next>>
\* The launch hook is retried while refused (425) and verifies once the pane is registered.
HookVerify == /\ registered /\ ~verified /\ verified' = TRUE
              /\ UNCHANGED <<registered, writer, turn, body, next>>
WriterCommit == /\ verified /\ writer = "reserved" /\ writer' = "owned"
                /\ UNCHANGED <<registered, verified, turn, body, next>>
EndTurn == /\ turn = "running" /\ turn' = "ended"
           /\ UNCHANGED <<registered, verified, writer, body, next>>
\* The writer posts the ended turn's body from its source, from the source's first byte.
WriterPost == /\ writer = "owned" /\ turn = "ended" /\ body = "unposted" /\ body' = "posted"
              /\ UNCHANGED <<registered, verified, writer, turn, next>>
NextStart == /\ turn = "ended" /\ next = "queued" /\ next' = "started"
             /\ UNCHANGED <<registered, verified, writer, turn, body>>

Next == RehydratePass \/ HookVerify \/ WriterCommit \/ EndTurn \/ WriterPost
        \/ NextStart
Spec == Init /\ [][Next]_vars /\ WF_vars(HookVerify) /\ WF_vars(WriterCommit)
        /\ WF_vars(EndTurn) /\ WF_vars(WriterPost) /\ WF_vars(NextStart)

OnePost == body \in {"unposted", "posted"}
BodyPosted == <>(body = "posted")
NextTurnStarts == <>(next = "started")
=============================================================================
