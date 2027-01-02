------------------------- MODULE AgyScreenFinish -------------------------
EXTENDS Naturals
CONSTANT Fixed
VARIABLES phase, child, inputs, seen, answered, reply, rest, running,
          typing, saved, notices

vars == <<phase, child, inputs, seen, answered, reply, rest, running,
          typing, saved, notices>>
log == <<child, inputs, seen, answered, reply, rest>>
Final == reply /\ rest /\ seen = inputs
Open == phase \in {"following", "waiting"}

Init == /\ phase = "following" /\ running = TRUE /\ typing = TRUE
        /\ child \in BOOLEAN /\ reply = FALSE /\ rest = FALSE
        /\ inputs = {} /\ seen = {} /\ answered = {}
        /\ saved = {} /\ notices = {}

Join == /\ Open /\ \E id \in {1, 2} \ inputs : inputs' = inputs \cup {id}
        /\ UNCHANGED <<phase, child, seen, answered, reply, rest, running,
                       typing, saved, notices>>
Consume == /\ Open /\ seen # inputs
           /\ \E batch \in SUBSET (inputs \ seen) :
                  batch # {} /\ seen' = seen \cup batch
           /\ reply' = FALSE /\ rest' = FALSE /\ typing' = TRUE
           /\ UNCHANGED <<phase, child, inputs, answered, running, saved, notices>>
Reply == /\ Open /\ ~reply /\ reply' = TRUE /\ answered' = seen /\ typing' = FALSE
         /\ UNCHANGED <<phase, child, inputs, seen, rest, running, saved, notices>>
Rest == /\ Open /\ ~rest /\ rest' = TRUE
        /\ UNCHANGED <<phase, child, inputs, seen, answered, reply, running,
                       typing, saved, notices>>
ExitChild == /\ Open /\ child /\ child' = FALSE
             /\ UNCHANGED <<phase, inputs, seen, answered, reply, rest, running,
                            typing, saved, notices>>
Crash == /\ phase \in {"following", "cancelled", "sealed"}
         /\ phase' = IF Open THEN "boot" ELSE phase
         /\ running' = FALSE /\ typing' = FALSE /\ UNCHANGED <<log, saved, notices>>
Adopt == /\ phase = "boot" /\ phase' = "reading"
         /\ running' = ~Fixed /\ UNCHANGED <<log, typing, saved, notices>>
Read == /\ (Open \/ phase = "reading")
        /\ \E stop \in BOOLEAN :
              phase' = CASE stop /\ ~(Fixed /\ Final) -> "cancelled"
                         [] ~stop /\ Final /\ child /\ ~Fixed -> "waiting"
                         [] Final /\ (Fixed \/ (~child /\ ~stop)) -> "sealed"
                         [] OTHER -> "following"
        /\ running' = (phase' \in {"following", "waiting"} \/ running)
        /\ typing' = (phase' = "following" /\ ~reply)
        /\ saved' = IF Fixed /\ phase' # "following" THEN answered ELSE {}
        /\ UNCHANGED <<log, notices>>
Deliver == /\ phase \in {"cancelled", "sealed"}
           /\ notices' = IF phase = "cancelled" THEN inputs \ saved ELSE {}
           /\ phase' = "idle" /\ running' = FALSE /\ typing' = FALSE
           /\ UNCHANGED <<log, saved>>
Next == Join \/ Consume \/ Reply \/ Rest \/ ExitChild \/ Crash \/ Adopt
        \/ Read \/ Deliver
Spec == Init /\ [][Next]_vars /\ WF_vars(Deliver)

FinalSeals == [][(Read /\ Final) => phase' = "sealed"]_vars
NoChildWait == phase # "waiting"
NoRevival == (Final /\ phase = "reading") => ~running
OnlyUnanswered == [][(Deliver /\ phase = "cancelled") =>
                       notices' = inputs \ answered]_vars
NoEarlySeal == phase = "sealed" => Final
QueueReleased == phase = "idle" => ~running /\ ~typing
Settles == phase \in {"sealed", "cancelled"} ~> phase = "idle"
=============================================================================
