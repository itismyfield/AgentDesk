------------------------- MODULE WriterThreadLaunch -------------------------
\* #8118: a new Claude thread under a reserved parent. Its writer posts the body from the
\* verified launch source; the bridge's terminal sees the body held from Legacy.
\* registered: the pane's runtime binding exists, so the launch hook can verify its source.
\* row: the bridge's inflight row once its turn ended ("none" or "kept" for a cleanup retry).
EXTENDS Naturals
CONSTANTS Fix, Mut
VARIABLES registered, verified, writer, turn, row, body, next
vars == <<registered, verified, writer, turn, row, body, next>>

Early == Fix = "after" /\ Mut # "noEarly"
Handoff == Fix = "after" /\ Mut # "keepRow"

Init == /\ registered = Early          \* the launch registers before its first input
        /\ verified = FALSE /\ writer = "reserved" /\ turn = "running"
        /\ row = "live" /\ body = "unposted" /\ next = "queued"

\* A rehydrate pass: in the incident it ran and still left the writer without a source,
\* so nothing makes it happen in time (no fairness).
RehydratePass == /\ ~registered /\ registered' = TRUE
                 /\ UNCHANGED <<verified, writer, turn, row, body, next>>
\* The launch hook is retried while refused (425) and verifies once the pane is registered.
HookVerify == /\ registered /\ ~verified /\ verified' = TRUE
              /\ UNCHANGED <<registered, writer, turn, row, body, next>>
WriterCommit == /\ verified /\ writer = "reserved" /\ writer' = "owned"
                /\ UNCHANGED <<registered, verified, turn, row, body, next>>
EndTurn == /\ turn = "running" /\ turn' = "ended"
           /\ UNCHANGED <<registered, verified, writer, row, body, next>>
\* Bridge terminal: an owned channel's body is O's; a reserved one is held from Legacy.
Terminal == /\ turn = "ended" /\ row = "live"
            /\ row' = IF writer = "owned" \/ Handoff THEN "none" ELSE "kept"
            /\ UNCHANGED <<registered, verified, writer, turn, body, next>>
\* The writer posts the ended turn's body from its source, from the source's first byte.
WriterPost == /\ writer = "owned" /\ turn = "ended" /\ body = "unposted" /\ body' = "posted"
              /\ UNCHANGED <<registered, verified, writer, turn, row, next>>
\* A kept row is released only by an unrelated later completion (no fairness).
ReleaseKept == /\ row = "kept" /\ row' = "none"
               /\ UNCHANGED <<registered, verified, writer, turn, body, next>>
NextStart == /\ turn = "ended" /\ row = "none" /\ next = "queued" /\ next' = "started"
             /\ UNCHANGED <<registered, verified, writer, turn, row, body>>

Next == RehydratePass \/ HookVerify \/ WriterCommit \/ EndTurn \/ Terminal \/ WriterPost
        \/ ReleaseKept \/ NextStart
Spec == Init /\ [][Next]_vars /\ WF_vars(HookVerify) /\ WF_vars(WriterCommit)
        /\ WF_vars(EndTurn) /\ WF_vars(Terminal) /\ WF_vars(WriterPost) /\ WF_vars(NextStart)

\* No ended turn's row holds the channel for a retry nothing runs.
NoIdleRow == ~(turn = "ended" /\ row = "kept")
\* Legacy never posts a held body, so the writer's post is the only one.
OnePost == body \in {"unposted", "posted"}
BodyPosted == <>(body = "posted")
NextTurnStarts == <>(next = "started")
=============================================================================
