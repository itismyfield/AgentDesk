------------------------- MODULE AgyScreenFinish -------------------------
EXTENDS Naturals
CONSTANT Fixed
VARIABLES phase, child, inputs, seen, answered, reply, rest, later, running,
          typing, saved, notices, owned, decision

vars == <<phase, child, inputs, seen, answered, reply, rest, later, running,
          typing, saved, notices, owned, decision>>
log == <<child, inputs, seen, answered, reply, rest, later>>
Answered == reply /\ seen = inputs
Final == Answered /\ rest
Ended == Answered /\ (rest \/ later) /\ decision \in {"none","sealed"}
Judge == IF decision # "none" THEN decision ELSE IF Ended THEN "sealed" ELSE "following"
Open == phase \in {"following", "waiting"}

Init == /\ phase = "following" /\ running = TRUE /\ typing = TRUE
        /\ child \in BOOLEAN /\ reply = FALSE /\ rest = FALSE /\ later = FALSE
        /\ inputs = {0} /\ seen = {0} /\ answered = {}
        /\ saved = {} /\ notices = {} /\ owned = TRUE /\ decision = "none"

Join == /\ Open /\ \E id \in {1, 2} \ inputs : inputs' = inputs \cup {id}
        /\ UNCHANGED <<phase, child, seen, answered, reply, rest, later,
                       running, typing, saved, notices, owned, decision>>
Consume == /\ Open /\ seen # inputs
           /\ \E batch \in SUBSET (inputs \ seen) :
                  batch # {} /\ seen' = seen \cup batch
           /\ reply' = FALSE /\ rest' = FALSE /\ typing' = TRUE
           /\ UNCHANGED <<phase, child, inputs, answered, later, running,
                          saved, notices, owned, decision>>
Reply == /\ Open /\ ~reply /\ reply' = TRUE /\ answered' = seen /\ typing' = FALSE
         /\ UNCHANGED <<phase, child, inputs, seen, rest, later, running,
                        saved, notices, owned, decision>>
Rest == /\ Open /\ ~rest /\ rest' = TRUE
        /\ UNCHANGED <<phase, child, inputs, seen, answered, reply, later,
                       running, typing, saved, notices, owned, decision>>
ExitChild == /\ Open /\ child /\ child' = FALSE
             /\ UNCHANGED <<phase, inputs, seen, answered, reply, rest, later,
                            running, typing, saved, notices, owned, decision>>
Wake == /\ (Open \/ phase = "boot") /\ Answered /\ ~later
        /\ later' = TRUE /\ rest' = FALSE
        /\ UNCHANGED <<phase, child, inputs, seen, answered, reply,
                       running, typing, saved, notices, owned, decision>>
LoseAuthority == /\ Open /\ phase' = "boot" /\ typing' = FALSE
                 /\ UNCHANGED <<log, running, saved, notices, owned, decision>>
Crash == /\ phase \in {"following", "boot", "cancelled", "sealed", "expired"}
         /\ phase' = "boot"
         /\ running' = FALSE /\ typing' = FALSE /\ owned' \in {owned, FALSE}
         /\ UNCHANGED <<log, saved, notices, decision>>
Adopt == /\ phase = "boot" /\ phase' = "reading"
         /\ running' = (running \/ ~Fixed) /\ owned' = (owned \/ Fixed)
         /\ UNCHANGED <<log, typing, saved, notices, decision>>
Deny == /\ phase = "boot" /\ ~owned /\ phase' = "denied"
        /\ running' = FALSE /\ typing' = FALSE
        /\ UNCHANGED <<log, saved, notices, owned, decision>>
Retry == /\ phase = "denied" /\ phase' = "boot"
         /\ UNCHANGED <<log, running, typing, saved, notices, owned, decision>>
Read == /\ (Open \/ phase = "reading")
        /\ \E stop \in BOOLEAN :
              phase' = CASE Fixed /\ Judge # "following" -> Judge
                         [] ~Fixed /\ stop -> "cancelled"
                         [] ~Fixed /\ ~stop /\ Final /\ child -> "waiting"
                         [] ~Fixed /\ ~stop /\ Final /\ ~child -> "sealed"
                         [] Fixed /\ ~Ended /\ stop -> "cancelled"
                         [] OTHER -> "following"
        /\ running' = (phase' \in {"following", "waiting"} \/ running)
        /\ typing' = (phase' = "following" /\ (~reply \/ later))
        /\ saved' = IF Fixed /\ phase' # "following" THEN answered ELSE {}
        /\ decision' = IF Fixed /\ phase' # "following" THEN phase' ELSE decision
        /\ UNCHANGED <<log, notices, owned>>
LoseOwner == /\ phase = "following" /\ ~owned
             /\ phase' = "boot" /\ typing' = FALSE
             /\ UNCHANGED <<log, running, saved, notices, owned, decision>>
Expire == /\ phase = "following" /\ owned /\ reply /\ rest /\ seen # inputs
          /\ phase' = "expired" /\ typing' = FALSE /\ saved' = answered
          /\ decision' = "expired"
          /\ UNCHANGED <<log, running, notices, owned>>
Deliver == /\ phase \in {"cancelled", "sealed", "expired"}
           /\ notices' = IF phase = "cancelled" THEN inputs \ saved ELSE {}
           /\ phase' = "idle" /\ running' = FALSE /\ typing' = FALSE
           /\ owned' = FALSE /\ UNCHANGED <<log, saved, decision>>
Next == Join \/ Consume \/ Reply \/ Rest \/ ExitChild \/ Wake \/ Deny \/ Retry
        \/ LoseAuthority \/ Crash \/ Adopt \/ Read
        \/ LoseOwner \/ Expire \/ Deliver
Spec == Init /\ [][Next]_vars /\ SF_vars(Deliver)
        /\ SF_vars(Adopt) /\ WF_vars(Retry) /\ WF_vars(Read) /\ SF_vars(Expire)

DecisionImmutable == [][decision # "none" => decision' = decision]_vars
SingleJudgeParity == [][(Read /\ decision = "none" /\ Answered) =>
                           ((phase' = "sealed") <=> (rest \/ later))]_vars
ClaimBlocksMailbox == phase = "denied" => ~running /\ ~typing /\ ~owned
EndedSeals == [][(Read /\ Ended) => phase' = "sealed"]_vars
NoChildWait == phase # "waiting"
NoRevival == [][Adopt => (running' => running)]_vars
OnlyUnanswered == [][(Deliver /\ phase = "cancelled") =>
                       notices' = inputs \ answered]_vars
NoEarlySeal == phase = "sealed" => Answered /\ (rest \/ later)
QueueReleased == phase = "idle" => ~running /\ ~typing /\ ~owned
Settles == phase \in {"sealed", "cancelled", "expired"} ~> phase = "idle"
OwnerKept == phase = "following" => owned
FinishedCloses == (reply /\ rest) ~> (phase = "idle" \/ ~reply \/ ~rest)
=============================================================================
