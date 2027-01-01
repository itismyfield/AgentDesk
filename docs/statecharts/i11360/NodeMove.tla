--------------------------- MODULE NodeMove ---------------------------
EXTENDS Naturals, Sequences
VARIABLES owner, gate, queue, sent, active, login, wait, notified, notices, restart, proof, route, cached, cancelled, destination, ambiguous, card
inputs == <<queue, sent, cancelled>>
signals == <<login, wait, notified, notices>>
stored == <<owner, route, cached, inputs, signals>>
vars == <<stored, gate, active, restart, proof, destination, ambiguous, card>>
Init ==
    /\ card = <<>> /\ ambiguous \in BOOLEAN
    /\ destination = "unknown"
    /\ owner = 0 /\ gate = "open" /\ queue = <<1>> /\ sent = <<>> /\ cancelled = FALSE
    /\ active = FALSE /\ login = FALSE /\ wait = FALSE /\ notified = FALSE
    /\ notices = 0 /\ restart = FALSE /\ route = "admitted" /\ cached = TRUE
    /\ proof \in {"quiet", "dead", "busy", "sibling", "offline", "unknown", "legacy"}
Ready == gate = "open" /\ route = "admitted" /\ ~active /\ queue # <<>> /\ ~wait
Auth ==
    /\ Ready /\ ~login /\ wait' = TRUE /\ notified' = TRUE
    /\ notices' = IF notified THEN notices ELSE notices + 1
    /\ UNCHANGED <<owner, gate, inputs, active, login, restart, proof, route, cached>>
Drop ==
    /\ owner = 0 /\ gate = "open" /\ queue \in {<<1>>, <<1,2>>} /\ ~active
    /\ cancelled' = TRUE /\ queue' = Tail(queue) /\ wait' = FALSE
    /\ notified' = FALSE /\ notices' = 0
    /\ UNCHANGED <<owner, sent, active, login, restart, proof, route, cached>>
Cancel == Drop /\ UNCHANGED gate
NewPost ==
    /\ gate = "open" /\ Len(queue) + Len(sent) = (IF cancelled THEN 0 ELSE 1)
    /\ queue' = Append(queue, 2) /\ wait' = FALSE /\ login' \in BOOLEAN
    /\ UNCHANGED <<owner, gate, sent, active, notified, notices, restart, proof, route, cached, cancelled>>
Prompt ==
    /\ Ready /\ login /\ active' = TRUE
    /\ sent' = Append(sent, Head(queue)) /\ queue' = Tail(queue)
    /\ UNCHANGED <<owner, gate, signals, restart, proof, route, cached, cancelled>>
Finish ==
    /\ active /\ active' = FALSE
    /\ UNCHANGED <<stored, gate, restart, proof>>
Unproven == ambiguous /\ ~cancelled /\ sent = <<>> /\ queue # <<>>
Offer ==
    /\ gate = "checking" /\ Unproven /\ card = <<>>
    /\ card' = queue /\ gate' = "open"
    /\ UNCHANGED <<stored, active, restart, proof, destination>>
Keep ==
    /\ card # <<>> /\ card' = <<>>
    /\ UNCHANGED <<stored, active, restart, proof, gate, destination>>
Refresh ==
    /\ card # <<>> /\ card # queue
    /\ card' = IF Unproven THEN queue ELSE <<>>
    /\ UNCHANGED <<stored, active, restart, proof, gate, destination>>
Destination ==
    /\ destination' \in {"ready", "required", "unknown"}
    /\ gate' = IF destination' = "required" THEN "open" ELSE "checking"
CancelAndMove ==
    /\ card = queue /\ Unproven /\ Drop
    /\ card' = <<>> /\ Destination
Check ==
    /\ owner = 0 /\ ~active /\ gate = "open" /\ card = <<>>
    /\ Destination
    /\ UNCHANGED <<stored, active, restart, proof>>
Confirm ==
    /\ gate = "checking" /\ ~Unproven /\ proof \in {"quiet", "dead"} /\ gate' = "confirmed"
    /\ UNCHANGED <<stored, active, restart, proof>>
Return ==
    /\ gate = "confirmed" /\ owner' = 1 /\ route' = "held" /\ gate' = "open"
    /\ login' \in (IF destination = "ready" THEN {TRUE} ELSE BOOLEAN) /\ wait' = FALSE
    /\ UNCHANGED <<inputs, active, notified, notices, restart, proof, cached>>
Release ==
    /\ owner = 1 /\ cached /\ cached' = FALSE
    /\ UNCHANGED <<owner, gate, inputs, active, signals, restart, proof, route>>
AdvancePending ==
    /\ route = "held" /\ gate = "open" /\ route' = "admitted"
    /\ cached' = IF owner = 0 THEN TRUE ELSE cached
    /\ UNCHANGED <<owner, gate, inputs, active, signals, restart, proof>>
Refuse ==
    /\ gate = "checking" /\ proof \notin {"quiet", "dead"}
    /\ gate' = "open" /\ UNCHANGED <<stored, active, restart, proof>>
Timeout ==
    /\ gate \in {"checking", "confirmed"} /\ gate' = "open"
    /\ UNCHANGED <<stored, active, restart, proof>>
Restart ==
    /\ ~restart /\ card' = <<>> /\ restart' = TRUE /\ gate' = "open"
    /\ UNCHANGED <<stored, active, proof>>
Next == UNCHANGED ambiguous /\
        (Offer \/ Refresh \/ Keep \/ CancelAndMove \/ (Restart /\ UNCHANGED destination)
         \/ (UNCHANGED card /\ (Check \/ (UNCHANGED destination /\
            (Auth \/ Cancel \/ NewPost \/ Prompt \/ Finish \/ Confirm \/ Return \/ Release
             \/ AdvancePending \/ Refuse \/ Timeout)))))
Spec == Init /\ [][Next]_vars
Ordered == (sent \o queue) \in (IF cancelled THEN {<<>>, <<2>>} ELSE {<<1>>, <<1,2>>})
Fenced == (owner = 1 => ~Unproven) /\ (card # <<>> => owner = 0 /\ gate = "open")
          /\ (active => gate = "open") /\ (owner = 1 => proof \in {"quiet","dead"})
          /\ (destination = "required" => (owner = 0 /\ gate = "open"))
Once == notices <= 1 /\ (wait => notified /\ ~login /\ queue # <<>>)
Preserved == owner = 0 => (cached /\ route = "admitted" /\ (notices = 1 => notified))
=======================================================================
