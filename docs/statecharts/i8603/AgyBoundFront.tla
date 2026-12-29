------------------------ MODULE AgyBoundFront ------------------------
EXTENDS Naturals, Sequences
VARIABLES source, fault, busy, author, queue, outage, restarted, sent, refused, notice, card
vars == <<source, fault, busy, author, queue, outage, restarted, sent, refused, notice, card>>
fixed == <<source, fault, author>>
Init ==
    /\ source \in {"imessage", "a2ui_card", "handoff"}
    /\ fault \in {"none", "old", "text", "parent", "admission"}
    /\ busy \in BOOLEAN
    /\ author = IF fault = "old" THEN 1 ELSE 200
    /\ queue = <<"first", "next">>
    /\ outage \in {"db", "writer", "none"}
    /\ restarted = FALSE /\ sent = {} /\ refused = FALSE
    /\ notice = "none"
    /\ card = IF source = "a2ui_card" THEN "pressed" ELSE "absent"
EndTurn ==
    /\ busy /\ busy' = FALSE
    /\ UNCHANGED <<fixed, queue, outage, restarted, sent, refused, notice, card>>
Restart ==
    /\ ~restarted /\ restarted' = TRUE
    /\ UNCHANGED <<fixed, busy, queue, outage, sent, refused, notice, card>>
Retry ==
    /\ ~busy /\ outage # "none" /\ outage' = "none"
    /\ UNCHANGED <<fixed, busy, queue, restarted, sent, refused, notice, card>>
Ready == ~busy /\ outage = "none" /\ queue # <<>>
Matches == author = 200 /\ fault \notin {"text", "parent", "admission"}
Deliver ==
    /\ Ready /\ (Head(queue) = "next" \/ Matches)
    /\ sent' = sent \cup {Head(queue)} /\ queue' = Tail(queue)
    /\ UNCHANGED <<fixed, busy, outage, restarted, refused, notice, card>>
Reject ==
    /\ ~busy /\ outage # "db" /\ queue = <<"first", "next">>
    /\ ~Matches /\ (outage = "none" \/ fault # "parent")
    /\ queue' = Tail(queue) /\ refused' = TRUE /\ notice' = "owed"
    /\ UNCHANGED <<fixed, busy, outage, restarted, sent, card>>
NewerPress ==
    /\ card = "pressed" /\ card' = "newer"
    /\ UNCHANGED <<fixed, busy, queue, outage, restarted, sent, refused, notice>>
CommitDrop ==
    /\ notice = "owed" /\ outage # "db" /\ notice' = "outbox"
    /\ card' = IF card = "pressed" THEN "dirty" ELSE card
    /\ UNCHANGED <<fixed, busy, queue, outage, restarted, sent, refused>>
Redisplay ==
    /\ card = "dirty" /\ card' = "live"
    /\ UNCHANGED <<fixed, busy, queue, outage, restarted, sent, refused, notice>>
Next == EndTurn \/ Restart \/ Retry \/ Deliver \/ Reject \/ NewerPress \/ CommitDrop \/ Redisplay
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
Safety ==
    /\ ("first" \in sent => Matches)
    /\ (refused => ~Matches /\ notice # "none")
    /\ (card \in {"live", "dirty"} => refused /\ notice = "outbox")
    /\ ("next" \in sent => ("first" \in sent \/ refused))
    /\ (busy => sent = {} /\ ~refused)
Progress == <>("next" \in sent /\ IF fault = "none" THEN "first" \in sent
                 ELSE refused /\ notice = "outbox" /\ card \in {"absent", "newer", "live"})
NewerSafe == [](card = "newer" => [] (card = "newer"))
=====================================================================
