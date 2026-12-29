--------------------------- MODULE NodeMove ---------------------------
EXTENDS Naturals, Sequences
VARIABLES owner, gate, queue, sent, active, login, wait, notices, restart, proof
vars == <<owner, gate, queue, sent, active, login, wait, notices, restart, proof>>
inputs == <<queue, sent>>
signals == <<login, wait, notices>>
Init ==
    /\ owner = 0 /\ gate = "open" /\ queue = <<1>> /\ sent = <<>>
    /\ active = FALSE /\ login = FALSE /\ wait = FALSE /\ notices = 0 /\ restart = FALSE
    /\ proof \in {"quiet", "dead", "busy", "offline", "unknown", "legacy"}
Ready == gate = "open" /\ ~active /\ queue # <<>> /\ ~wait
Auth ==
    /\ Ready /\ ~login /\ wait' = TRUE /\ notices' = IF notices = 0 THEN 1 ELSE notices
    /\ UNCHANGED <<owner, gate, inputs, active, login, restart, proof>>
NewPost ==
    /\ gate = "open" /\ Len(queue) + Len(sent) = 1
    /\ queue' = Append(queue, 2) /\ wait' = FALSE /\ login' \in BOOLEAN
    /\ UNCHANGED <<owner, gate, sent, active, notices, restart, proof>>
Prompt ==
    /\ Ready /\ login /\ active' = TRUE
    /\ sent' = Append(sent, Head(queue)) /\ queue' = Tail(queue)
    /\ UNCHANGED <<owner, gate, signals, restart, proof>>
Finish ==
    /\ active /\ active' = FALSE
    /\ UNCHANGED <<owner, gate, inputs, signals, restart, proof>>
Hold ==
    /\ owner = 0 /\ ~active /\ gate = "open" /\ gate' = "held"
    /\ UNCHANGED <<owner, inputs, active, signals, restart, proof>>
Release ==
    /\ gate = "held" /\ gate' = "released"
    /\ UNCHANGED <<owner, inputs, active, signals, restart, proof>>
Confirm ==
    /\ gate = "released" /\ proof \in {"quiet", "dead"} /\ gate' = "ended"
    /\ UNCHANGED <<owner, inputs, active, signals, restart, proof>>
Return ==
    /\ gate = "ended" /\ owner' = 1 /\ gate' = "open" /\ login' = TRUE /\ wait' = FALSE
    /\ UNCHANGED <<inputs, active, notices, restart, proof>>
Restart ==
    /\ ~restart /\ restart' = TRUE /\ gate' = IF gate = "ended" THEN "released" ELSE gate
    /\ UNCHANGED <<owner, inputs, active, signals, proof>>
Refuse ==
    /\ active \/ proof \in {"busy", "offline", "unknown", "legacy"}
    /\ UNCHANGED vars
Next == Auth \/ NewPost \/ Prompt \/ Finish \/ Hold \/ Release \/ Confirm \/ Return \/ Restart \/ Refuse
Spec == Init /\ [][Next]_vars
Ordered == (sent \o queue) \in {<<1>>, <<1,2>>}
Fenced == (active => gate = "open") /\ (owner = 1 => proof \in {"quiet","dead"})
Once == notices <= 1 /\ (wait => ~login /\ queue # <<>>)
=======================================================================
