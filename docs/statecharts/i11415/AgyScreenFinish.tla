------------------------- MODULE AgyScreenFinish -------------------------
EXTENDS Naturals
CONSTANT Fixed
VARIABLES phase, child, inputs, seen, answered, reply, rest, later, running,
          typing, saved, notices, owned, stopping, recorded

vars == <<phase, child, inputs, seen, answered, reply, rest, later, running,
          typing, saved, notices, owned, stopping, recorded>>
log == <<child, inputs, seen, answered, reply, rest, later>>
Answered == reply /\ seen = inputs
Final == Answered /\ rest
Ended == Final \/ (phase = "reading" /\ Answered /\ later)
Open == phase \in {"following", "waiting"}

Init == /\ phase = "following" /\ running = TRUE /\ typing = TRUE
        /\ child \in BOOLEAN /\ reply = FALSE /\ rest = FALSE /\ later = FALSE
        /\ inputs = {0} /\ seen = {0} /\ answered = {}
        /\ saved = {} /\ notices = {} /\ owned = TRUE
        /\ stopping = FALSE /\ recorded = {}

Join == /\ Open /\ \E id \in {1, 2} \ inputs : inputs' = inputs \cup {id}
        /\ UNCHANGED <<phase, child, seen, answered, reply, rest, later,
                       running, typing, saved, notices, owned, stopping, recorded>>
Consume == /\ Open /\ seen # inputs
           /\ \E batch \in SUBSET (inputs \ seen) :
                  batch # {} /\ seen' = seen \cup batch
           /\ reply' = FALSE /\ rest' = FALSE /\ typing' = TRUE
           /\ UNCHANGED <<phase, child, inputs, answered, later, running,
                          saved, notices, owned, stopping, recorded>>
BeginStop == /\ Open /\ ~stopping /\ stopping' = TRUE
             /\ UNCHANGED <<phase, log, running, typing, saved, notices, owned, recorded>>
Reply == /\ Open /\ ~reply /\ reply' = TRUE /\ answered' = seen /\ typing' = FALSE
         /\ recorded' = IF Fixed \/ ~stopping THEN seen ELSE recorded
         /\ UNCHANGED <<phase, child, inputs, seen, rest, later, running,
                        saved, notices, owned, stopping>>
Rest == /\ Open /\ ~rest /\ rest' = TRUE
        /\ UNCHANGED <<phase, child, inputs, seen, answered, reply, later,
                       running, typing, saved, notices, owned, stopping, recorded>>
ExitChild == /\ Open /\ child /\ child' = FALSE
             /\ UNCHANGED <<phase, inputs, seen, answered, reply, rest, later,
                            running, typing, saved, notices, owned, stopping, recorded>>
Continue == /\ Open /\ Answered /\ ~rest /\ child
            /\ child' = FALSE /\ reply' = FALSE /\ typing' = TRUE
            /\ UNCHANGED <<phase, inputs, seen, answered, rest, later, running,
                           saved, notices, owned, stopping, recorded>>
WakeUnowned == /\ phase = "boot" /\ Answered /\ ~later
               /\ later' = TRUE /\ rest' = FALSE
               /\ UNCHANGED <<phase, child, inputs, seen, answered, reply,
                              running, typing, saved, notices, owned, stopping, recorded>>
LoseAuthority == /\ Open /\ phase' = "boot" /\ typing' = FALSE /\ stopping' = FALSE
                 /\ UNCHANGED <<log, running, saved, notices, owned, recorded>>
Crash == /\ phase \in {"following", "boot", "cancelled", "killed", "sealed", "expired"}
         /\ phase' = IF Open THEN "boot" ELSE phase
         /\ running' = FALSE /\ typing' = FALSE /\ owned' \in {owned, FALSE}
         /\ stopping' = IF Open THEN FALSE ELSE stopping
         /\ UNCHANGED <<log, saved, notices, recorded>>
Adopt == /\ phase = "boot" /\ phase' = "reading"
         /\ running' = (running \/ ~Fixed) /\ owned' = (owned \/ Fixed)
         /\ UNCHANGED <<log, typing, saved, notices, stopping, recorded>>
Read == /\ (Open \/ phase = "reading")
        /\ LET rec == IF phase = "reading" /\ Fixed THEN answered ELSE recorded
           IN \E stop \in BOOLEAN :
                /\ phase' = CASE Fixed /\ Ended /\ ~stopping -> "sealed"
                              [] ~Fixed /\ (stop \/ stopping) -> "cancelled"
                              [] ~Fixed /\ ~(stop \/ stopping) /\ Final /\ child -> "waiting"
                              [] ~Fixed /\ ~(stop \/ stopping) /\ Final /\ ~child -> "sealed"
                              [] Fixed /\ (~Ended \/ stopping) /\ (stop \/ stopping) -> "cancelled"
                              [] OTHER -> "following"
                /\ running' = (phase' \in {"following", "waiting"} \/ running)
                /\ typing' = (phase' = "following" /\ (~reply \/ later))
                /\ saved' = IF Fixed /\ phase' # "following" THEN rec ELSE {}
                /\ recorded' = rec
        /\ UNCHANGED <<log, notices, owned, stopping>>
ForceKill == /\ (Open \/ phase = "reading")
             /\ LET rec == IF phase = "reading" /\ Fixed THEN answered ELSE recorded
                IN /\ phase' = CASE ~stopping /\ Answered -> "sealed"
                                 [] ~stopping /\ reply /\ seen # inputs -> "expired"
                                 [] stopping -> "cancelled"
                                 [] OTHER -> "killed"
                   /\ saved' = IF Fixed \/ phase' = "killed" THEN rec ELSE {}
                   /\ recorded' = rec
             /\ rest' = TRUE /\ typing' = FALSE
             /\ UNCHANGED <<child, inputs, seen, answered, reply, later,
                            running, notices, owned, stopping>>
LoseOwner == /\ phase = "following" /\ ~owned
             /\ phase' = "boot" /\ typing' = FALSE /\ stopping' = FALSE
             /\ UNCHANGED <<log, running, saved, notices, owned, recorded>>
Expire == /\ phase = "following" /\ owned /\ ~stopping /\ reply /\ rest /\ seen # inputs
          /\ phase' = "expired" /\ typing' = FALSE /\ saved' = recorded
          /\ UNCHANGED <<log, running, notices, owned, stopping, recorded>>
Deliver == /\ phase \in {"cancelled", "killed", "sealed", "expired"}
           /\ notices' = CASE phase = "cancelled" -> inputs \ saved
                           [] phase = "killed" -> (IF Fixed THEN inputs ELSE seen) \ saved
                           [] OTHER -> {}
           /\ phase' = "idle" /\ running' = FALSE /\ typing' = FALSE
           /\ owned' = FALSE /\ stopping' = FALSE
           /\ UNCHANGED <<log, saved, recorded>>
Next == Join \/ Consume \/ BeginStop \/ Reply \/ Rest \/ ExitChild \/ Continue
        \/ WakeUnowned \/ LoseAuthority \/ Crash \/ Adopt \/ Read \/ ForceKill
        \/ LoseOwner \/ Expire \/ Deliver
Spec == Init /\ [][Next]_vars /\ WF_vars(Deliver)
        /\ WF_vars(Adopt) /\ WF_vars(Read) /\ SF_vars(Expire)

EndedSeals == [][(Read /\ Ended /\ ~stopping) => phase' = "sealed"]_vars
NoChildWait == phase # "waiting"
NoRevival == [][Adopt => (running' => running)]_vars
OnlyUnanswered == [][(Deliver /\ phase \in {"cancelled", "killed"}) =>
                       notices' = inputs \ answered]_vars
NoEarlySeal == phase = "sealed" => Answered /\ (rest \/ later)
QueueReleased == phase = "idle" => ~running /\ ~typing /\ ~owned
Settles == phase \in {"sealed", "cancelled", "killed", "expired"} ~> phase = "idle"
OwnerKept == phase = "following" => owned
FinishedCloses == (reply /\ rest) ~> (phase = "idle" \/ ~reply \/ ~rest)
=============================================================================
